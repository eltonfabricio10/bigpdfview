use crate::cache::LruCache;
use crate::dialogs::build_document_properties_dialog;
use crate::document_actions::OpenDocumentContext;
use crate::engine::{RenderError, RenderedPage};
use crate::keyboard::KeyAction;
use crate::navigation::{
    change_zoom, fit_page, fit_width, handle_key_action, navigate_to, rotate_page,
};
use crate::page_geometry::{ContinuousGeometry, GeometryKey};
use crate::page_texture::CachedPage;
use crate::page_view::PageView;
use crate::poppler_service::{EventReceiver, PopplerService};
use crate::print_flow::PrintExpectation;
use crate::printing::{needs_raster, ManualPassKind, PrintOptions, PrintService};
use crate::rendering::{
    drain_events, present_page, request_render, request_render_with_viewport,
    request_visible_continuous_pages, schedule_prefetch, search_current_page,
};
#[cfg(test)]
use crate::session::{
    last_directory_for_home, last_window_geometry_for_home, newest_valid_recent_document,
    normalize_recent_paths, remember_last_directory_for_home, remember_window_geometry_for_home,
};
use crate::session::{load_document_view, remember_last_document, remember_recent_document};
use crate::viewer_state::{RenderKey, ViewerState, ZoomMode, DEFAULT_ZOOM};
use crate::window::DocumentControllerParams;
use adw::prelude::*;
use gtk::gio;
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::AtomicU64;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[cfg(test)]
use std::fs;

#[cfg(test)]
use crate::keyboard::resolve_key_action;
#[cfg(test)]
use crate::viewer_state::apply_render_request;

pub(crate) const CACHE_LIMIT_BYTES: usize = 128 * 1024 * 1024;

type StateChangeHook = Rc<dyn Fn() + 'static>;
type ShortcutSettingsHook = Rc<dyn Fn(&HashMap<String, String>) + 'static>;
type PendingView = (Instant, PathBuf, i32, f64, i32, String, String, i32, bool);
/// Geometria do contínuo guardada com a chave do layout dela.
type GeometryCacheEntry = (GeometryKey, Rc<ContinuousGeometry>);

/// Monotonic controller ids, stable for the controller's lifetime (B30).
/// The sidebar and the menus used to key "seen" controllers by the
/// address of their state, which a new controller could reuse after the
/// old one was dropped — and then its hooks were never subscribed.
/// Ids never repeat.
static NEXT_CONTROLLER_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_controller_id() -> u64 {
    NEXT_CONTROLLER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct SearchResponse {
    pub(crate) query: String,
    pub(crate) pivot_page: i32,
    pub(crate) result: Result<crate::engine::DocumentSearchResult, String>,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedPageMetadata {
    pub page_count: i32,
    pub page_width_points: f64,
    pub page_height_points: f64,
}

/// Texto de estado enquanto o trabalho é enviado/renderizado:
/// diz o que está acontecendo (direto, renderizando, salvando,
/// qual passada do manual) e como cancelar.
fn print_sending_status(options: &PrintOptions) -> String {
    if options.print_to_file.is_some() {
        return crate::i18n::tr("Saving the PDF… Click the printer button to cancel.");
    }
    let printer = options
        .printer
        .clone()
        .unwrap_or_else(|| crate::i18n::tr("default"));
    let args = [("printer", printer)];
    match options.manual_duplex_pass {
        Some(ManualPassKind::Front) => crate::i18n::trf(
            "Sending the front side of the manual two-sided printing to the {printer} printer… Click the printer button to cancel.",
            &args,
        ),
        Some(ManualPassKind::Back) => crate::i18n::trf(
            "Sending the back side of the manual two-sided printing to the {printer} printer… Click the printer button to cancel.",
            &args,
        ),
        None if needs_raster(options) => crate::i18n::trf(
            "Preparing the pages and sending them to the {printer} printer… A large document may take a while. Click the printer button to cancel.",
            &args,
        ),
        None => crate::i18n::trf(
            "Sending the PDF to the {printer} printer… Click the printer button to cancel.",
            &args,
        ),
    }
}

/// Chrome compartilhado da janela: os mesmos widgets para
/// todas as abas (título, botão de imprimir, hosts, toasts).
pub(crate) struct WindowChrome {
    pub(crate) app: adw::Application,
    pub(crate) window: adw::ApplicationWindow,
    pub(crate) title: gtk::Label,
    pub(crate) print_button: gtk::Button,
    pub(crate) toolbar_host: gtk::Box,
    pub(crate) search_host: gtk::Box,
    /// Toasts da janela (compartilhado): feedback visível mesmo
    /// sem documento, onde a barra de status não aparece.
    pub(crate) toast_overlay: adw::ToastOverlay,
}

/// Serviços compartilhados da janela (Poppler, impressão,
/// gerenciador de abas): fechar uma aba não os encerra.
pub(crate) struct SharedServices {
    pub(crate) tab_manager: Weak<RefCell<crate::document_tabs::DocumentTabManager>>,
    pub(crate) poppler: Arc<PopplerService>,
    pub(crate) printer: Rc<PrintService>,
}

/// Widgets próprios desta aba (página, barra, busca, status,
/// banner de OCR): nascem e morrem com a aba.
pub(crate) struct TabWidgets {
    pub(crate) area: PageView,
    pub(crate) scrolled: gtk::ScrolledWindow,
    pub(crate) first_page_button: gtk::Button,
    pub(crate) previous_button: gtk::Button,
    pub(crate) page_entry: gtk::Entry,
    pub(crate) page_indicator: gtk::Stack,
    pub(crate) page_total: gtk::Label,
    pub(crate) next_button: gtk::Button,
    pub(crate) last_page_button: gtk::Button,
    pub(crate) mirror_button: gtk::Button,
    pub(crate) highlight_button: gtk::Button,
    pub(crate) highlight_swatch: gtk::DrawingArea,
    pub(crate) layout_toggle: gtk::Button,
    pub(crate) fit_width_button: gtk::Button,
    pub(crate) fit_page_button: gtk::Button,
    pub(crate) zoom_button: gtk::MenuButton,
    /// Presets percentuais do menu do botão de zoom, preenchidos
    /// na ligação da aba para a marca do zoom atual acompanhar.
    pub(crate) zoom_preset_buttons: Rc<RefCell<Vec<(gtk::Button, f64)>>>,
    pub(crate) search_entry: gtk::SearchEntry,
    pub(crate) search_case_sensitive: gtk::CheckButton,
    pub(crate) search_whole_words: gtk::CheckButton,
    pub(crate) search_highlight_all: gtk::CheckButton,
    pub(crate) search_previous_button: gtk::Button,
    pub(crate) search_next_button: gtk::Button,
    /// Contagem "n de N" na própria barra de busca.
    pub(crate) search_count_label: gtk::Label,
    pub(crate) status: gtk::Label,
    /// Spinner discreto enquanto a página pedida não chega: espera
    /// sem sinal parece clique ignorado.
    pub(crate) status_spinner: gtk::Spinner,
    pub(crate) toolbar: gtk::Box,
    pub(crate) search_bar: gtk::Box,
    pub(crate) root: gtk::Box,
    /// Banner de oferta/progresso de OCR (acima da barra de
    /// status, sem bloquear a leitura).
    pub(crate) ocr_banner: gtk::Box,
    pub(crate) ocr_banner_label: gtk::Label,
    pub(crate) ocr_banner_button: gtk::Button,
    pub(crate) ocr_banner_dismiss: gtk::Button,
    /// Botão de cancelar a abertura, na barra de status.
    pub(crate) opening_cancel_button: gtk::Button,
    pub(crate) status_row: gtk::Box,
    /// Tela inicial da guia vazia (recentes + Abrir), quando
    /// esta aba nasceu pelo botão + sem documento.
    pub(crate) empty_state: RefCell<Option<Rc<crate::empty_state::EmptyState>>>,
}

/// Vista já repedida pela rede final da página branca:
/// documento, página, escala em milésimos e rotação.
pub(crate) type WhitePageRetryKey = (PathBuf, i32, i64, i32);

/// Origem de um gesto de zoom da roda, para ancorar a rolagem.
#[derive(Clone, Copy)]
pub(crate) struct WheelZoomAnchor {
    pub(crate) origin_scale: f64,
    pub(crate) page_index: i32,
    pub(crate) scroll: f64,
    pub(crate) hscroll: f64,
    /// Topo da página da âncora na escala de origem (contínuo).
    pub(crate) origin_top: Option<f64>,
}

/// Estado e canais desta aba: documento, caches, gerações,
/// hooks e trabalhos em andamento. Tudo em Rc/Cell/Arc: o
/// controlador em si NÃO é clonável — quem precisa dele
/// segura o Rc<ViewerController>.
pub(crate) struct TabRuntime {
    pub(crate) state: Rc<RefCell<ViewerState>>,
    /// Texturas das páginas já renderizadas (orçamento global de
    /// memória em `cache.rs`; fechar a aba libera tudo).
    pub(crate) cache: Rc<RefCell<LruCache<RenderKey, CachedPage>>>,
    pub(crate) page_metadata: Rc<RefCell<HashMap<RenderKey, CachedPageMetadata>>>,
    /// Textura da página atual, mesmo fora do cache (prévia de zoom
    /// e página ainda carregando a escala nova).
    pub(crate) page_image: Rc<RefCell<Option<CachedPage>>>,
    /// Cobrança da página atual no orçamento global quando ela
    /// vive fora do cache (inserção recusada pelo teto): sem isto
    /// ela era memória não contada por aba.
    pub(crate) page_image_charge: Rc<RefCell<Option<crate::cache::BudgetCharge>>>,
    /// Última página branca já repedida pela pintura (documento,
    /// página, escala em milésimos, rotação): a rede final pede
    /// o conteúdo de volta uma vez por vista, sem laço em erro.
    pub(crate) white_page_retry: Rc<RefCell<Option<WhitePageRetryKey>>>,
    /// Donos do spinner: render e impressão esperam separados —
    /// terminar um não apaga o sinal do outro.
    pub(crate) spinner_render_wait: Rc<Cell<bool>>,
    pub(crate) spinner_print_wait: Rc<Cell<bool>>,
    /// Página à qual a mensagem útil atual pertence (ocorrência de
    /// busca, impressão). A rotina de apresentação da página não a
    /// sobrescreve enquanto o usuário estiver nessa página.
    pub(crate) sticky_status_page: Rc<Cell<Option<i32>>>,
    pub(crate) state_change_hooks: Rc<RefCell<Vec<StateChangeHook>>>,
    pub(crate) shortcut_settings_hooks: Rc<RefCell<Vec<ShortcutSettingsHook>>>,
    pub(crate) search_generation: Arc<AtomicU64>,
    /// Caixa de eventos do serviço Poppler para esta aba (página,
    /// busca, tamanhos): drenada quando o serviço acorda a interface.
    pub(crate) event_receiver: Rc<RefCell<Option<EventReceiver>>>,
    /// Número do tratador de acorde desta aba (`ui_dispatch`).
    pub(crate) dispatch_token: Rc<Cell<u64>>,
    /// Monotonic id, stable for the controller's lifetime (B30).
    pub(crate) id: u64,
    /// Weak self-reference, set right after construction: methods that
    /// only have `&self` need the `Rc` para agendar drenagem/flush.
    pub(crate) weak_self: RefCell<Weak<ViewerController>>,
    /// Verdadeiro enquanto o flush da vista pendente já está agendado.
    pub(crate) pending_view_flush_scheduled: Rc<Cell<bool>>,
    /// Generation of the document search currently running, or 0 when
    /// none is (B15): a stale response must not clear the flag of a
    /// newer search.
    pub(crate) search_in_flight: Rc<Cell<u64>>,
    /// Path whose per-page sizes are being loaded, or None (B15).
    pub(crate) page_sizes_in_flight: Rc<RefCell<Option<PathBuf>>>,
    /// Last time the render worker was restarted (B3): restarts are
    /// throttled so a page that kills the worker on every render does
    /// not spin a restart loop.
    pub(crate) worker_restarted_at: Rc<RefCell<Option<Instant>>>,
    /// The document view waiting to be persisted, with the time it was
    /// last updated (B24). Writing the session file on every navigation
    /// fsyncs the disk on the hot path; the view is flushed by o flush agendado
    /// 500 ms depois da última mudança, or immediately on close.
    pub(crate) pending_view: Rc<RefCell<Option<PendingView>>>,
    /// Generation counter for the search debounce (B23): each toggle
    /// schedules a search 250 ms out, and only the latest one runs.
    pub(crate) search_debounce_generation: Arc<AtomicU64>,
    /// True from opening a document until its first page is presented
    /// (or fails): heavy sidebar work (outline, properties,
    /// thumbnails, page sizes) waits for the page the user wants to
    /// check/print instead of competing with it for the Poppler lock.
    pub(crate) first_page_pending: Rc<Cell<bool>>,
    /// True while code (not the user) is positioning the continuous
    /// scroll: the scroll handler must not treat that as the user
    /// scrolling to another page.
    pub(crate) suppress_scroll_sync: Rc<Cell<bool>>,
    /// Generation + flag for the delayed (±2) prefetch: it only runs
    /// ~250 ms after the view settles, and only the latest schedule.
    pub(crate) prefetch_generation: Arc<AtomicU64>,
    pub(crate) prefetch_scheduled: Rc<Cell<bool>>,
    /// Coalesced wheel zoom: target scale accumulated during the
    /// gesture, rendered once when the wheel pauses.
    pub(crate) zoom_pending_target: Rc<RefCell<Option<f64>>>,
    /// Resto fracionário da roda suave entre eventos do gesto.
    pub(crate) zoom_wheel_residual: Rc<Cell<f64>>,
    /// Âncora fixa da origem do gesto da roda: a rolagem de cada
    /// evento sai da origem, não do evento anterior — alternar
    /// +/− rápido não acumula deriva de arredondamento/clamp e
    /// voltar ao zoom inicial volta à rolagem inicial exata.
    pub(crate) zoom_gesture_anchor: Rc<RefCell<Option<WheelZoomAnchor>>>,
    /// Zoom da prévia durante o gesto da roda: a textura atual é
    /// escalada na tela neste zoom enquanto o render novo não é
    /// pedido (gesto assentado) nem chega.
    pub(crate) preview_scale: Rc<Cell<Option<f64>>>,
    /// Resolução do monitor (`scale_factor` do widget), atualizada
    /// ao realizar e ao mudar de monitor.
    pub(crate) device_scale: Rc<Cell<f64>>,
    /// Geometria do contínuo em cache, por chave de layout.
    pub(crate) geometry: Rc<RefCell<Option<GeometryCacheEntry>>>,
    pub(crate) zoom_generation: Arc<AtomicU64>,
    /// Trabalhos de impressão enviados e ainda sem resultado, na
    /// ordem do envio: é assim que o resultado da frente do manual
    /// (ou do salvar como PDF) é reconhecido quando volta.
    pub(crate) print_expectations: Rc<RefCell<std::collections::VecDeque<PrintExpectation>>>,
    /// Progresso da impressão aberta pelo diálogo (diálogo de
    /// opções inativo atrás), se houver.
    pub(crate) print_progress: Rc<RefCell<Option<Rc<crate::print_progress::PrintProgress>>>>,
    /// Uso diário desta aba: seleção, links, OCR em memória.
    pub(crate) daily: Rc<RefCell<crate::daily_state::DailyState>>,
    /// Abertura assíncrona em andamento nesta aba (estado visível
    /// "abrindo…" com cancelar), se houver.
    pub(crate) opening: Rc<RefCell<Option<crate::open_flow::Opening>>>,
    /// Documento protegido esperando a senha nesta aba: o diálogo
    /// só aparece quando a aba fica ativa, para uma aba restaurada
    /// em segundo plano não travar as outras com um modal.
    pub(crate) password_pending: Rc<RefCell<Option<PathBuf>>>,
}

/// Controlador de uma aba: só agrupa as quatro responsabilidades
/// acima (antes eram 71 campos soltos e clonáveis num objeto só).
pub(crate) struct ViewerController {
    pub(crate) chrome: WindowChrome,
    pub(crate) services: SharedServices,
    pub(crate) widgets: TabWidgets,
    pub(crate) runtime: TabRuntime,
}

impl ViewerController {
    /// Tab shutdown: unregister this tab from the shared poppler and
    /// printer. The shared workers keep running for the other tabs;
    /// they only stop when the application window closes.
    pub(crate) fn shutdown(&self) {
        self.runtime
            .search_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.runtime.search_in_flight.set(0);
        *self.runtime.page_sizes_in_flight.borrow_mut() = None;
        self.cancel_pending_zoom();
        self.runtime
            .prefetch_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.runtime.prefetch_scheduled.set(false);
        // Fechar a aba cancela os pedidos dela no serviço sem afetar
        // as outras abas.
        // Fechar a aba libera as texturas dela (devolve o
        // orçamento global para as outras abas).
        self.runtime.cache.borrow_mut().clear();
        *self.runtime.page_image.borrow_mut() = None;
        *self.runtime.page_image_charge.borrow_mut() = None;
        *self.runtime.geometry.borrow_mut() = None;
        // Fechar a aba cancela OCR em andamento e descarta seleção.
        if let Some(cancel) = &self.runtime.daily.borrow().ocr_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.runtime.daily.borrow_mut().clear_document();
        self.widgets.ocr_banner.set_visible(false);
        self.services.poppler.unregister_owner(self.runtime.id);
        self.services.printer.unregister_owner(self.runtime.id);
        crate::ui_dispatch::unregister(self.runtime.dispatch_token.replace(0));
    }

    /// Registra esta aba como dona no serviço Poppler e na impressão,
    /// com o acorde que drena as respostas por evento (sem poll).
    pub(crate) fn register_as_owner(&self) {
        if self.runtime.dispatch_token.get() == 0 {
            let weak = self.runtime.weak_self.borrow().clone();
            let token = crate::ui_dispatch::register(Rc::new(move || match weak.upgrade() {
                Some(controller) => {
                    controller.drain_events();
                    true
                }
                None => false,
            }));
            self.runtime.dispatch_token.set(token);
        }
        let token = self.runtime.dispatch_token.get();
        let wake = if token != 0 {
            Some(crate::ui_dispatch::wake_fn(token))
        } else {
            None
        };
        self.services
            .poppler
            .register_owner(self.runtime.id, wake.clone());
        if let Some(receiver) = self.services.poppler.take_receiver(self.runtime.id) {
            *self.runtime.event_receiver.borrow_mut() = Some(receiver);
        }
        self.services.printer.register_owner(self.runtime.id, wake);
    }

    /// Positions the continuous scroll from code (explicit navigation,
    /// fit, layout switch, search match) without the scroll handler
    /// reading it back as user scrolling.
    pub(crate) fn set_scroll_value_programmatic(&self, value: f64) {
        self.runtime.suppress_scroll_sync.set(true);
        self.widgets.scrolled.vadjustment().set_value(value);
        self.runtime.suppress_scroll_sync.set(false);
    }

    /// Coalesced Ctrl+wheel zoom: accumulate the target scale during
    /// the gesture (label follows immediately) and render once, when
    /// the wheel pauses for 120 ms, instead of rendering every
    /// intermediate step.
    pub(crate) fn queue_wheel_zoom(&self, delta_y: f64) {
        let (page_count, current_scale) = {
            let state = self.runtime.state.borrow();
            (state.page_count, state.scale)
        };
        if page_count <= 0 || delta_y == 0.0 {
            return;
        }
        // Frações da roda suave acumulam até um passo; inverter
        // cancela o resto (ver `wheel_zoom_steps`).
        let (steps, residual) =
            crate::navigation::wheel_zoom_steps(delta_y, self.runtime.zoom_wheel_residual.get());
        self.runtime.zoom_wheel_residual.set(residual);
        if steps == 0 {
            return;
        }
        // Configurações em memória: a roda não relê o disco.
        let step = crate::session::ZOOM_STEP;
        {
            // Zoom pela roda é zoom manual: sai do modo fit.
            let mut state = self.runtime.state.borrow_mut();
            state.zoom_mode = ZoomMode::Manual;
            state.fit_target_scale = None;
        }
        let base = self
            .runtime
            .zoom_pending_target
            .borrow()
            .unwrap_or(current_scale);
        let raw_target = base + f64::from(steps) * step;
        let target = crate::viewer_state::sanitize_scale(raw_target);
        if (target - raw_target).abs() > f64::EPSILON {
            // Encostou no limite: resto acumulado não vira
            // dívida para a volta (elástico ao inverter).
            self.runtime.zoom_wheel_residual.set(0.0);
        }
        // Âncora fixa da origem do gesto: cada evento ancora a
        // rolagem na origem, não no evento anterior. Recalcular
        // evento a evento acumulava deriva de clamp/arredondamento
        // na alternância rápida +/− e a página pulava (relato do
        // relato, teste de estresse).
        let anchor = {
            let mut slot = self.runtime.zoom_gesture_anchor.borrow_mut();
            if slot.is_none() {
                let (layout_mode, page_index) = {
                    let state = self.runtime.state.borrow();
                    (state.layout_mode, state.page_index)
                };
                let origin_scale = self.display_scale();
                *slot = Some(WheelZoomAnchor {
                    origin_scale,
                    page_index,
                    scroll: self.widgets.scrolled.vadjustment().value(),
                    hscroll: self.widgets.scrolled.hadjustment().value(),
                    origin_top: (layout_mode == crate::viewer_state::LayoutMode::Continuous)
                        .then(|| self.continuous_geometry(origin_scale).page_top(page_index)),
                });
            }
            slot.expect("âncora recém-criada")
        };
        let new_top = anchor
            .origin_top
            .map(|_| self.continuous_geometry(target).page_top(anchor.page_index));
        *self.runtime.zoom_pending_target.borrow_mut() = Some(target);
        self.widgets
            .zoom_button
            .set_label(&format!("{:.0}%", target * 100.0));
        // Prévia na hora: a textura atual escala na tela neste
        // zoom (canvas e pintura seguem o zoom de exibição); o
        // render novo só é pedido quando a roda assenta, e troca
        // sem piscar porque o retângulo de destino é o mesmo.
        self.runtime.preview_scale.set(Some(target));
        self.sync_zoom_buttons();
        crate::rendering::update_canvas_size(self);
        // Mesmo ponto de leitura, ancorado na origem do gesto:
        // voltar ao zoom inicial volta à rolagem inicial exata.
        if anchor.origin_scale > 0.0 {
            let adjustment = self.widgets.scrolled.vadjustment();
            let anchored = match (anchor.origin_top, new_top) {
                (Some(old_top), Some(new_top)) => crate::navigation::anchored_scroll(
                    crate::navigation::RefitAnchor::PreservePoint,
                    old_top,
                    anchor.scroll,
                    anchor.origin_scale,
                    new_top,
                    target,
                ),
                _ => anchor.scroll * target / anchor.origin_scale,
            };
            let max_value = (adjustment.upper() - adjustment.page_size()).max(adjustment.lower());
            self.set_scroll_value_programmatic(anchored.clamp(adjustment.lower(), max_value));
            let hadjustment = self.widgets.scrolled.hadjustment();
            let hmax = (hadjustment.upper() - hadjustment.page_size()).max(hadjustment.lower());
            hadjustment.set_value(
                (anchor.hscroll * target / anchor.origin_scale).clamp(hadjustment.lower(), hmax),
            );
        }
        self.widgets.area.queue_draw();
        let generation = self
            .runtime
            .zoom_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let weak = self.runtime.weak_self.borrow().clone();
        let zoom_generation = self.runtime.zoom_generation.clone();
        gtk::glib::timeout_add_local(Duration::from_millis(120), move || {
            if zoom_generation.load(std::sync::atomic::Ordering::Relaxed) != generation {
                return gtk::glib::ControlFlow::Break;
            }
            if let Some(controller) = weak.upgrade() {
                // Assenta direto no alvo, sem passar pelo
                // cancelamento que limpa a prévia: limpar voltava
                // o canvas ao zoom antigo por um quadro e depois
                // expandia de novo — o pulo elástico ao soltar a
                // roda. A prévia fica até o pedido de render trocar
                // a escala do estado para o mesmo alvo.
                let target = controller.runtime.zoom_pending_target.borrow_mut().take();
                *controller.runtime.zoom_gesture_anchor.borrow_mut() = None;
                controller.runtime.zoom_wheel_residual.set(0.0);
                if let Some(target) = target {
                    crate::navigation::set_zoom(&controller, target);
                    controller.notify_state_changed();
                }
            }
            gtk::glib::ControlFlow::Break
        });
    }

    pub(crate) fn cancel_pending_zoom(&self) {
        self.runtime
            .zoom_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *self.runtime.zoom_pending_target.borrow_mut() = None;
        *self.runtime.zoom_gesture_anchor.borrow_mut() = None;
        self.runtime.zoom_wheel_residual.set(0.0);
        if self.runtime.preview_scale.replace(None).is_some() {
            crate::rendering::update_canvas_size(self);
            self.widgets.area.queue_draw();
        }
    }

    /// Resolução do monitor para renderizar a textura, quantizada
    /// (1,0 no monitor comum; ver `page_texture`).
    pub(crate) fn device_scale(&self) -> f64 {
        crate::page_texture::quantize_device_scale(self.runtime.device_scale.get())
    }

    /// Zoom que a tela mostra agora: o da prévia durante o gesto
    /// da roda, senão o zoom assentado do estado.
    pub(crate) fn display_scale(&self) -> f64 {
        self.runtime
            .preview_scale
            .get()
            .unwrap_or_else(|| self.runtime.state.borrow().scale)
    }

    /// Geometria do contínuo neste zoom, do cache quando o layout
    /// não mudou (rolagem e pintura não recalculam por quadro).
    pub(crate) fn continuous_geometry(&self, scale: f64) -> Rc<ContinuousGeometry> {
        let key = {
            let state = self.runtime.state.borrow();
            GeometryKey::new(
                state.page_sizes_generation,
                state.page_count,
                scale,
                state.rotation,
                state.page_width_points,
                state.page_height_points,
            )
        };
        if let Some((cached_key, geometry)) = self.runtime.geometry.borrow().as_ref() {
            if *cached_key == key {
                return Rc::clone(geometry);
            }
        }
        let (sizes, fallback_width, fallback_height, page_count, rotation) = {
            let state = self.runtime.state.borrow();
            (
                state.page_sizes.clone(),
                state.page_width_points,
                state.page_height_points,
                state.page_count,
                state.rotation,
            )
        };
        let geometry = Rc::new(ContinuousGeometry::build(
            &sizes,
            fallback_width,
            fallback_height,
            page_count,
            scale,
            rotation,
        ));
        *self.runtime.geometry.borrow_mut() = Some((key, Rc::clone(&geometry)));
        geometry
    }

    /// The first page of a freshly opened document was presented (or
    /// failed): release the deferred sidebar work and page-sizes load.
    pub(crate) fn release_first_page(&self) {
        if !self.runtime.first_page_pending.replace(false) {
            return;
        }
        if let Some(path) = self.runtime.state.borrow().path.clone() {
            if self.runtime.state.borrow().page_sizes.is_empty() {
                self.start_page_sizes_load(path);
            }
        }
        self.notify_state_changed();
    }

    fn start_page_sizes_load(&self, path: PathBuf) {
        if self.runtime.page_sizes_in_flight.borrow().is_some() {
            return;
        }
        *self.runtime.page_sizes_in_flight.borrow_mut() = Some(path.clone());
        // Fatiado e cacheado no serviço; o resultado volta como evento
        // desta aba (tabela vazia em erro, como antes).
        self.services.poppler.page_sizes(self.runtime.id, path);
    }

    /// Agenda uma drenagem das caixas de resposta na thread da
    /// interface. As respostas em si acordam a interface por evento
    /// (serviço Poppler e impressão chamam o acorde do dono); isto é
    /// só para os pontos que antes ligavam o poll ao começar trabalho.
    pub(crate) fn ensure_drain_scheduled(&self) {
        crate::ui_dispatch::wake(self.runtime.dispatch_token.get());
    }

    /// Queues the current view for persistence (B24): the write itself
    /// happens 500 ms after the last change (timer único), or on
    /// close via `flush_pending_document_view`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn schedule_remember_document_view(
        &self,
        path: PathBuf,
        page_index: i32,
        scale: f64,
        rotation: i32,
        layout_mode: &str,
        zoom_mode: &str,
        sidebar_width: i32,
        mirrored: bool,
    ) {
        *self.runtime.pending_view.borrow_mut() = Some((
            Instant::now(),
            path,
            page_index,
            scale,
            rotation,
            layout_mode.to_string(),
            zoom_mode.to_string(),
            sidebar_width,
            mirrored,
        ));
        self.schedule_pending_view_flush();
    }

    /// Agenda o flush da vista pendente para 500 ms depois da última
    /// mudança (B24), sem poll: um timer único que se reagenda se a
    /// navegação continuou no meio.
    fn schedule_pending_view_flush(&self) {
        if self.runtime.pending_view_flush_scheduled.replace(true) {
            return;
        }
        let weak = self.runtime.weak_self.borrow().clone();
        gtk::glib::timeout_add_local(Duration::from_millis(500), move || {
            let Some(controller) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            let due = controller
                .runtime
                .pending_view
                .borrow()
                .as_ref()
                .is_some_and(|(queued_at, ..)| queued_at.elapsed() > Duration::from_millis(500));
            if due {
                controller.runtime.pending_view_flush_scheduled.set(false);
                controller.flush_pending_document_view();
                gtk::glib::ControlFlow::Break
            } else if controller.runtime.pending_view.borrow().is_some() {
                gtk::glib::ControlFlow::Continue
            } else {
                controller.runtime.pending_view_flush_scheduled.set(false);
                gtk::glib::ControlFlow::Break
            }
        });
    }

    /// Writes the queued view to the session file now, if any (B24).
    pub(crate) fn flush_pending_document_view(&self) {
        if let Some((
            _,
            path,
            page_index,
            scale,
            rotation,
            layout_mode,
            zoom_mode,
            sidebar_width,
            mirrored,
        )) = self.runtime.pending_view.borrow_mut().take()
        {
            crate::session::remember_document_view(
                &path,
                page_index,
                scale,
                rotation,
                &layout_mode,
                &zoom_mode,
                sidebar_width,
                mirrored,
            );
        }
    }

    pub(crate) fn clear_document_after_close(&self) {
        self.shutdown();
        self.clear_document_state();
        self.show_status(&crate::i18n::tr("Document closed"));
    }

    /// Clears every piece of document state (B12): both close paths —
    /// closing the tab and "Fechar aba" from the menu — run this
    /// same code, so they can no longer drift apart (the menu path
    /// used to leave history, generation, search buttons, the page
    /// spin, the title and the page total behind). Workers are NOT
    /// stopped here: the menu path keeps the controller (and its
    /// workers) alive for the next document, while the tab path stops
    /// them in `clear_document_after_close`.
    pub(crate) fn clear_document_state(&self) {
        // B24: persist the last view now, sem esperar o flush agendado.
        self.flush_pending_document_view();
        // Fechar é trancar: se nenhuma outra aba mostra este
        // caminho, o serviço fecha o documento e esquece a senha
        // dele — reabrir pede a senha de novo, mesmo na mesma
        // sessão. Com outra aba do mesmo documento aberta, a
        // senha continua enquanto ele estiver aberto.
        if let Some(path) = self.runtime.state.borrow().path.clone() {
            let still_open_elsewhere = self
                .services
                .tab_manager
                .upgrade()
                .map(|manager| manager.borrow().all_controllers())
                .unwrap_or_default()
                .iter()
                .any(|other| {
                    other.runtime.id != self.runtime.id
                        && other.runtime.state.borrow().path.as_ref() == Some(&path)
                });
            if !still_open_elsewhere {
                self.services.poppler.forget_document(path);
            }
        }
        // Cancel any search/render in flight for this document.
        self.runtime
            .search_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cancel_pending_zoom();
        self.runtime
            .prefetch_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.runtime.prefetch_scheduled.set(false);
        *self.runtime.password_pending.borrow_mut() = None;
        self.runtime.first_page_pending.set(false);
        self.runtime.search_in_flight.set(0);
        *self.runtime.page_sizes_in_flight.borrow_mut() = None;
        self.services.poppler.invalidate(self.runtime.id);
        let mut state = self.runtime.state.borrow_mut();
        state.path = None;
        state.page_index = 0;
        state.page_count = 0;
        state.page_width_points = 0.0;
        state.page_height_points = 0.0;
        state.page_sizes.clear();
        state.page_sizes_generation += 1;
        state.cache_fingerprint = None;
        state.search_query.clear();
        state.search_results.clear();
        state.search_highlights.clear();
        state.search_global_index = 0;
        state.search_index = 0;
        state.pending_search_rect = None;
        state.request_started = None;
        state.request_timeout_notified = false;
        state.scale = DEFAULT_ZOOM;
        state.zoom_mode = ZoomMode::FitPage;
        state.fit_target_scale = None;
        state.rotation = 0;
        state.layout_mode = crate::viewer_state::LayoutMode::default();
        drop(state);
        // The render cache belongs to the closed document: drop every
        // surface so a reopened file cannot show stale pages (B16).
        self.runtime.cache.borrow_mut().clear();
        self.runtime.page_metadata.borrow_mut().clear();
        *self.runtime.page_image.borrow_mut() = None;
        *self.runtime.page_image_charge.borrow_mut() = None;
        *self.runtime.geometry.borrow_mut() = None;
        self.runtime.daily.borrow_mut().clear_document();
        self.widgets.ocr_banner.set_visible(false);
        self.set_render_spinner(false);
        self.set_print_spinner(false);
        self.widgets.toolbar.set_sensitive(false);
        // Fechar ou cancelar uma aba em segundo plano não pode alterar
        // os controles compartilhados da aba que continua aberta.
        if self.is_active_tab() {
            self.chrome
                .print_button
                .set_icon_name("bigpdfview-printer-symbolic");
            self.chrome
                .print_button
                .set_tooltip_text(Some(&crate::i18n::tr(
                    "Send the current PDF to the printer",
                )));
            self.chrome.print_button.set_sensitive(false);
            self.chrome.title.set_text("BigPDFView");
        }
        self.runtime.sticky_status_page.set(None);
        self.widgets.search_previous_button.set_sensitive(false);
        self.widgets.search_next_button.set_sensitive(false);
        self.widgets.page_entry.set_sensitive(false);
        self.widgets.page_indicator.set_visible_child_name("empty");
        self.sync_page_nav_buttons(0, 0);
        self.widgets.zoom_button.set_sensitive(false);
        self.set_page_total("–");
        self.sync_layout_toggle_label();
        self.sync_mirror_button();
        self.sync_highlight_button();
        crate::rendering::update_canvas_size(self);
        self.widgets.area.queue_draw();
    }

    pub(crate) fn reset_after_close(&self) {
        // The removed controller has already been cleared and its workers stopped.
        self.chrome.print_button.set_sensitive(false);
        self.chrome.title.set_text("BigPDFView");
        self.show_status(&crate::i18n::tr("Open a PDF to get started"));
    }

    /// Campo de página mostra a página atual ao navegar, com a
    /// largura dos dígitos do total. Enquanto o usuário digita
    /// (campo com foco), não sobrescreve o texto dele: Enter/Esc
    /// devolvem o foco à página antes de sincronizar.
    pub(crate) fn set_page_entry_value(&self, page: i32) {
        let entry = &self.widgets.page_entry;
        let width = page_entry_width_chars(self.runtime.state.borrow().page_count);
        entry.set_width_chars(width);
        entry.set_max_width_chars(width);
        if !entry.has_focus() {
            entry.set_text(&page.to_string());
        }
    }

    /// Total ao lado do campo de página: "13 de 102", sem a
    /// barra. Sem páginas, "de –"; abrindo, "de …".
    pub(crate) fn set_page_total(&self, total: &str) {
        self.widgets.page_total.set_text(&crate::i18n::trf(
            "of {total}",
            &[("total", total.to_string())],
        ));
    }

    /// Botões de zoom mostram o estado desta aba: Largura/Página
    /// marcam o modo de ajuste ativo e o percentual clicado fica
    /// marcado nos presets do botão de zoom. Zoom manual fora de
    /// preset desmarca tudo; em Largura/Página nenhum percentual
    /// marca (a escala muda ao redimensionar). Sem isto não dava
    /// para saber em que zoom a aba estava.
    pub(crate) fn sync_zoom_buttons(&self) {
        let mode = self.runtime.state.borrow().zoom_mode;
        // display_scale inclui a prévia da roda: a marca anda
        // junto com o gesto, não só quando ele assenta.
        let scale = self.display_scale();
        crate::ui_helpers::mark_active_button(
            &self.widgets.fit_width_button,
            mode == ZoomMode::FitWidth,
        );
        crate::ui_helpers::mark_active_button(
            &self.widgets.fit_page_button,
            mode == ZoomMode::FitPage,
        );
        for (button, preset) in self.widgets.zoom_preset_buttons.borrow().iter() {
            crate::ui_helpers::mark_active_button(
                button,
                crate::viewer_state::zoom_preset_is_active(*preset, scale, mode),
            );
        }
    }

    pub(crate) fn sync_layout_toggle_label(&self) {
        // Ícone e texto mostram o modo atual, com os mesmos
        // desenhos Tabler do menu Exibir.
        let (icon, label) = match self.runtime.state.borrow().layout_mode {
            crate::viewer_state::LayoutMode::SinglePage => {
                ("bigpdfview-file-symbolic", crate::i18n::tr("Single page"))
            }
            crate::viewer_state::LayoutMode::Continuous => (
                "bigpdfview-layout-rows-symbolic",
                crate::i18n::tr("Continuous"),
            ),
            crate::viewer_state::LayoutMode::TwoPage => (
                "bigpdfview-columns-2-symbolic",
                crate::i18n::tr("Two pages"),
            ),
        };
        // Filho do botão é a linha ícone+texto montada na barra.
        if let Some(row) = self
            .widgets
            .layout_toggle
            .child()
            .and_then(|child| child.downcast::<gtk::Box>().ok())
        {
            if let Some(image) = row
                .first_child()
                .and_then(|child| child.downcast::<gtk::Image>().ok())
            {
                image.set_icon_name(Some(icon));
            }
            if let Some(text) = row
                .last_child()
                .and_then(|child| child.downcast::<gtk::Label>().ok())
            {
                text.set_text(&label);
            }
        }
    }

    /// Sensibilidade do conjunto de navegação de página num lugar
    /// só: primeira/anterior desligam na primeira página (e sem
    /// documento), última/próxima na última. Todos os caminhos
    /// que mudam página/contagem passam por aqui.
    pub(crate) fn sync_page_nav_buttons(&self, page_index: i32, page_count: i32) {
        let can_go_back = page_count > 0 && page_index > 0;
        let can_go_forward = page_count > 0 && page_index + 1 < page_count;
        self.widgets.first_page_button.set_sensitive(can_go_back);
        self.widgets.previous_button.set_sensitive(can_go_back);
        self.widgets.next_button.set_sensitive(can_go_forward);
        self.widgets.last_page_button.set_sensitive(can_go_forward);
    }

    /// Botão espelhar marcado enquanto a vista está espelhada.
    /// Faixa e tooltip do pincel acompanham a cor atual (outra
    /// aba pode ter trocado a cor).
    pub(crate) fn sync_highlight_button(&self) {
        let color = crate::text_highlight::current_color();
        crate::ui_helpers::set_highlight_swatch(&self.widgets.highlight_swatch, color);
        self.widgets
            .highlight_button
            .set_tooltip_text(Some(&crate::tab_toolbar::highlight_tooltip(color)));
        // Botão marcado enquanto o modo pincel está ligado;
        // cursor acompanha a cor trocada no seletor.
        let brush_active = self.runtime.daily.borrow().brush_active;
        crate::ui_helpers::mark_active_button(&self.widgets.highlight_button, brush_active);
        if brush_active {
            crate::text_highlight::set_brush_cursor(self);
        }
    }

    pub(crate) fn sync_mirror_button(&self) {
        crate::ui_helpers::mark_active_button(
            &self.widgets.mirror_button,
            self.runtime.state.borrow().mirrored,
        );
    }

    pub(crate) fn handle_key_action(&self, action: KeyAction) {
        handle_key_action(self, action);
        self.notify_state_changed();
    }

    pub(crate) fn show_search(&self) {
        self.widgets.search_bar.set_visible(true);
        self.chrome.search_host.set_visible(true);
        self.widgets.search_entry.grab_focus();
        self.widgets.search_entry.select_region(0, -1);
    }

    pub(crate) fn hide_search(&self) {
        self.widgets.search_bar.set_visible(false);
        self.chrome.search_host.set_visible(false);
        // Fechar limpa destaques/resultados e devolve o foco à
        // página: destaque órfão sem barra confundia a leitura.
        {
            let mut state = self.runtime.state.borrow_mut();
            state.search_results.clear();
            state.search_highlights.clear();
            state.search_global_index = 0;
            state.pending_search_rect = None;
        }
        self.runtime
            .search_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.widgets.search_previous_button.set_sensitive(false);
        self.widgets.search_next_button.set_sensitive(false);
        self.widgets.search_count_label.set_text("");
        self.widgets.area.queue_draw();
        self.widgets.area.grab_focus();
    }

    pub(crate) fn set_search_count_label(&self, text: &str) {
        self.widgets.search_count_label.set_text(text);
    }

    pub(crate) fn refresh_search_highlights(&self) {
        let index = {
            let state = self.runtime.state.borrow();
            if state.search_results.is_empty() {
                return;
            }
            state.search_global_index
        };
        self.focus_global_search_result(index);
    }

    pub(crate) fn subscribe_state_changes<F>(&self, hook: F)
    where
        F: Fn() + 'static,
    {
        self.runtime
            .state_change_hooks
            .borrow_mut()
            .push(Rc::new(hook));
    }

    pub(crate) fn subscribe_shortcut_settings_changes<F>(&self, hook: F)
    where
        F: Fn(&HashMap<String, String>) + 'static,
    {
        self.runtime
            .shortcut_settings_hooks
            .borrow_mut()
            .push(Rc::new(hook));
    }

    pub(crate) fn notify_shortcut_settings_changed(&self, shortcuts: &HashMap<String, String>) {
        // B18: snapshot the hooks before calling them — a hook may
        // subscribe another hook, which would panic on the borrow.
        let hooks = self.runtime.shortcut_settings_hooks.borrow().clone();
        for hook in &hooks {
            hook(shortcuts);
        }
    }

    pub(crate) fn apply_app_settings(&self, settings: &crate::session::AppSettings) {
        apply_theme(&settings.theme);
        // Todas as abas, não só a ativa: as outras ficavam com
        // atalhos velhos (A12).
        let controllers = self
            .services
            .tab_manager
            .upgrade()
            .map(|manager| manager.borrow().all_controllers())
            .filter(|controllers| !controllers.is_empty());
        match controllers {
            Some(controllers) => {
                for controller in controllers {
                    controller.notify_shortcut_settings_changed(&settings.shortcuts);
                    controller.notify_state_changed();
                }
            }
            None => {
                self.notify_shortcut_settings_changed(&settings.shortcuts);
                self.notify_state_changed();
            }
        }
    }

    /// Mensagem útil na barra de status: fica até o usuário sair da
    /// página (a rotina de apresentação não a apaga).
    pub(crate) fn show_status(&self, message: &str) {
        self.runtime
            .sticky_status_page
            .set(Some(self.runtime.state.borrow().page_index));
        self.widgets.status.set_text(message);
    }

    /// Mensagem de rotina (página apresentada, carregando): só
    /// aparece se não houver mensagem útil da página atual.
    pub(crate) fn show_routine_status(&self, message: &str) {
        if self.runtime.sticky_status_page.get() == Some(self.runtime.state.borrow().page_index) {
            return;
        }
        self.widgets.status.set_text(message);
    }

    /// Feedback passageiro visível mesmo sem documento (a barra
    /// de status não aparece nesse caso).
    pub(crate) fn show_toast(&self, message: &str) {
        self.chrome
            .toast_overlay
            .add_toast(adw::Toast::new(message));
    }

    /// Erro sério em diálogo, em português: abrir/imprimir que falha
    /// nunca é só uma linha de status que pode estar invisível.
    pub(crate) fn show_error_dialog(&self, heading: &str, body: &str) {
        crate::dialogs::show_error_dialog(&self.chrome.window, heading, body);
    }

    pub(crate) fn set_render_spinner(&self, waiting: bool) {
        self.runtime.spinner_render_wait.set(waiting);
        self.sync_spinner();
    }

    pub(crate) fn set_print_spinner(&self, waiting: bool) {
        self.runtime.spinner_print_wait.set(waiting);
        self.sync_spinner();
    }

    fn sync_spinner(&self) {
        if self.runtime.spinner_render_wait.get() || self.runtime.spinner_print_wait.get() {
            self.widgets.status_spinner.set_visible(true);
            self.widgets.status_spinner.start();
        } else {
            self.widgets.status_spinner.stop();
            self.widgets.status_spinner.set_visible(false);
        }
    }

    /// Ícone/tooltip do botão de imprimir para a aba ativa: só a
    /// dona do trabalho vê "cancelar"; outra aba imprime o dela.
    pub(crate) fn sync_print_button(&self) {
        if self.services.printer.has_active_job_for(self.runtime.id) {
            self.chrome
                .print_button
                .set_icon_name("bigpdfview-player-stop-symbolic");
            self.chrome
                .print_button
                .set_tooltip_text(Some(&crate::i18n::tr("Cancel printing")));
            self.chrome.print_button.set_sensitive(true);
        } else {
            self.chrome
                .print_button
                .set_icon_name("bigpdfview-printer-symbolic");
            let tooltip = if self.services.printer.has_active_job() {
                crate::i18n::tr(
                    "Print this document (another tab is printing; this one waits its turn)",
                )
            } else {
                crate::i18n::tr("Send the current PDF to the printer")
            };
            self.chrome.print_button.set_tooltip_text(Some(&tooltip));
            self.chrome
                .print_button
                .set_sensitive(self.runtime.state.borrow().path.is_some());
        }
    }

    pub(crate) fn notify_state_changed(&self) {
        self.sync_zoom_buttons();
        // B18: snapshot the hooks before calling them — a hook may
        // subscribe another hook, which would panic on the borrow.
        let hooks = self.runtime.state_change_hooks.borrow().clone();
        for hook in &hooks {
            hook();
        }
    }

    /// Abre um documento nesta aba sem congelar a janela: a
    /// validação roda no serviço, a aba mostra "abrindo…" com
    /// cancelar, e senha/erro chegam por evento (ver `open_flow`).
    /// `close_tab` = aba nasceu para este documento (fechar no
    /// erro/cancelamento, sem aba fantasma); sem ele, é a aba
    /// inicial retomando o último documento.
    pub(crate) fn open_document(&self, path: PathBuf) {
        if let Some(controller) = self.runtime.weak_self.borrow().upgrade() {
            crate::open_flow::begin_open(&controller, path, false);
        }
    }

    pub(crate) fn is_empty_tab(&self) -> bool {
        self.widgets.empty_state.borrow().is_some()
            && self.runtime.state.borrow().path.is_none()
            && self.runtime.opening.borrow().is_none()
    }

    pub(crate) fn show_empty_tab_state(&self) {
        if let Some(state) = self.widgets.empty_state.borrow().as_ref() {
            state.refresh();
            state.root.set_visible(true);
            self.widgets.scrolled.set_visible(false);
            self.widgets.ocr_banner.set_visible(false);
            self.widgets.status_row.set_visible(false);
            if self.is_active_tab() {
                self.chrome.title.set_text("BigPDFView");
                // Barra fica no lugar, só desabilitada: sumir
                // fazia a faixa de abas pular na troca.
                self.chrome.toolbar_host.set_visible(true);
                self.widgets.toolbar.set_sensitive(false);
                self.chrome.search_host.set_visible(false);
                self.chrome.print_button.set_sensitive(false);
            }
            // A tela inicial entra numa aba recém-criada: sem
            // pedir relayout, a área nascia em branco até trocar
            // de aba (medido em captura).
            state.root.queue_resize();
            state.root.queue_draw();
            self.widgets.root.queue_resize();
            self.widgets.root.queue_draw();
            self.chrome.window.queue_resize();
            self.chrome.window.queue_draw();
        }
    }

    pub(crate) fn hide_empty_tab_state(&self) {
        if let Some(state) = self.widgets.empty_state.borrow().as_ref() {
            state.root.set_visible(false);
            self.widgets.scrolled.set_visible(true);
            self.widgets.status_row.set_visible(true);
            if self.is_active_tab() {
                self.chrome.toolbar_host.set_visible(true);
            }
        }
    }

    /// Opens a document that was already validated (by
    /// `open_document_in_new_tab`, which validates before creating the
    /// tab so a bad file leaves no empty tab behind).
    /// Esta aba é a ativa? Documento que termina de abrir em
    /// segundo plano (restauração de sessão) não pode tocar no
    /// cabeçalho compartilhado nem virar o "último documento".
    pub(crate) fn is_active_tab(&self) -> bool {
        self.services
            .tab_manager
            .upgrade()
            .and_then(|manager| manager.borrow().active_controller())
            .is_some_and(|active| active.runtime.id == self.runtime.id)
    }

    pub(crate) fn open_document_validated(&self, path: PathBuf) {
        // Pré-carrega impressoras e opções da inicial em
        // segundo plano: ao abrir a impressão, o diálogo já
        // nasce pronto, sem o combo de papel dar mexida
        // quando a sonda volta (pedido do usuário).
        crate::print_preload::preload_in_background(
            self.services.printer.backend().clone(),
            crate::session::with_current_app_settings(|settings| settings.last_printer.clone()),
        );
        self.widgets.toolbar.set_sensitive(true);
        if self.is_active_tab() {
            remember_last_document(&path);
        }
        self.runtime
            .search_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        remember_recent_document(&path);
        self.widgets.page_entry.set_sensitive(false);
        self.sync_page_nav_buttons(0, 0);
        self.widgets.zoom_button.set_sensitive(false);
        self.widgets.page_indicator.set_visible_child_name("page");
        self.set_page_total("…");
        self.widgets.zoom_button.set_label("—");
        if self.is_active_tab() {
            self.chrome.print_button.set_sensitive(true);
            // A aba é criada antes de o documento abrir: o hook de aba
            // ativa viu "sem documento" e desabilitou a toolbar.
            self.chrome.toolbar_host.set_visible(true);
            let filename = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| crate::i18n::tr("PDF document"));
            self.chrome.title.set_text(&filename);
        }

        {
            // Configurações em memória, sem reler o disco.
            let (default_layout, default_zoom_mode, default_sidebar_width) =
                crate::session::with_current_app_settings(|settings| {
                    (
                        settings.default_layout.clone(),
                        settings.default_zoom_mode.clone(),
                        crate::session::default_sidebar_width(&settings.thumbnail_size),
                    )
                });
            let mut state = self.runtime.state.borrow_mut();
            state.path = Some(path.clone());
            state.page_index = 0;
            state.page_count = 0;
            state.page_width_points = 0.0;
            state.page_height_points = 0.0;
            state.scale = DEFAULT_ZOOM;
            // Padrão de abertura: página inteira ajustada, sem corte.
            // A escala exata é calculada quando a primeira página é
            // apresentada (dimensões + área visível conhecidas) e o
            // reajuste acontece antes de liberar as barras laterais.
            state.zoom_mode = ZoomMode::from_str(&default_zoom_mode);
            state.fit_target_scale = None;
            state.rotation = 0;
            state.mirrored = false;
            state.layout_mode = crate::viewer_state::LayoutMode::from_str(&default_layout);
            state.search_query.clear();
            state.search_results.clear();
            state.search_global_index = 0;
            state.search_highlights.clear();
            self.widgets.search_previous_button.set_sensitive(false);
            self.widgets.search_next_button.set_sensitive(false);
            state.search_index = 0;
            state.pending_search_rect = None;
            // Barra por documento: a largura guardada dele, ou o
            // padrão (última usada) para documento novo.
            state.sidebar_width = crate::session::document_sidebar_width(0, default_sidebar_width);
            if let Some(saved) = load_document_view(&path) {
                state.sidebar_width = crate::session::document_sidebar_width(
                    saved.sidebar_width,
                    default_sidebar_width,
                );
                // Lembrando por documento: página, zoom (escala e
                // modo), rotação e espelhamento. Em modo fit, a
                // escala salva é só o ponto de partida; a
                // apresentação reajusta para o tamanho atual da
                // janela. Em modo manual, o zoom escolhido é
                // preservado em vez de cair no ajuste padrão.
                state.page_index = saved.page_index.max(0);
                state.scale = crate::viewer_state::sanitize_scale(saved.scale);
                state.zoom_mode = ZoomMode::from_str(&saved.zoom_mode);
                // O layout configurado nas Preferências continua
                // valendo ao abrir o documento.
                state.rotation = crate::viewer_state::normalize_rotation(saved.rotation);
                state.mirrored = saved.mirrored;
            }
        }
        self.sync_layout_toggle_label();
        self.sync_mirror_button();
        self.sync_highlight_button();
        self.runtime.sticky_status_page.set(None);
        self.show_routine_status(&crate::i18n::tr("Loading the first page…"));
        self.set_render_spinner(true);
        self.cancel_pending_zoom();
        self.runtime
            .prefetch_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.runtime.prefetch_scheduled.set(false);
        // A fresh document means fresh geometry and a fresh cache identity.
        {
            let mut state = self.runtime.state.borrow_mut();
            state.page_sizes.clear();
            state.page_sizes_generation += 1;
        }
        self.runtime.state.borrow_mut().cache_fingerprint = None;
        self.runtime.state.borrow_mut().request_timeout_notified = false;
        // Serviço compartilhado, respostas roteadas a esta aba.
        self.register_as_owner();
        // First page first: enqueue it before notifying the sidebars,
        // and hold outline/properties/thumbnails/page-sizes until it
        // is presented (`release_first_page`). Opening, checking and
        // printing must not wait behind sidebar parses.
        self.runtime.first_page_pending.set(true);
        // Textura e canvas do documento anterior saem já: a
        // folha velha escalada pelo marcador de partida era
        // outra forma de passar pelo 100% antes do layout.
        *self.runtime.page_image.borrow_mut() = None;
        *self.runtime.page_image_charge.borrow_mut() = None;
        *self.runtime.geometry.borrow_mut() = None;
        self.widgets
            .area
            .set_content_width(self.widgets.scrolled.width().max(1));
        self.widgets
            .area
            .set_content_height(self.widgets.scrolled.height().max(1));
        self.widgets.area.queue_draw();
        let page_index = self.runtime.state.borrow().page_index;
        self.set_page_entry_value(page_index.saturating_add(1));
        // Primeira página direto no layout/escala salva, com a
        // área visível final (barra deste documento descontada)
        // e sem pedir nada enquanto ela não existe.
        match self.runtime.weak_self.borrow().upgrade() {
            Some(controller) => crate::initial_open::request_initial_page(&controller, path),
            None => {
                let (scale, rotation) = {
                    let state = self.runtime.state.borrow();
                    (state.scale, state.rotation)
                };
                self.request_render(path, page_index, scale, rotation);
            }
        }
        self.notify_state_changed();
        // Abertura em segundo plano não deve roubar o foco da aba ativa.
        if self.is_active_tab() {
            self.widgets.area.grab_focus();
        }
    }

    pub(crate) fn navigate_to(&self, page_index: i32) {
        self.cancel_pending_zoom();
        navigate_to(self, page_index);
        self.notify_state_changed();
    }

    pub(crate) fn change_zoom(&self, delta: f64) {
        self.cancel_pending_zoom();
        change_zoom(self, delta);
        self.notify_state_changed();
    }

    pub(crate) fn set_zoom(&self, scale: f64) {
        self.cancel_pending_zoom();
        crate::navigation::set_zoom(self, scale);
        self.notify_state_changed();
    }

    pub(crate) fn rotate_page(&self, delta: i32) {
        self.cancel_pending_zoom();
        rotate_page(self, delta);
        self.notify_state_changed();
    }

    /// Switches the display mode (single / continuous / two-page) with a
    /// real visible effect: canvas size, renders of the visible pages and
    /// the toggle label are all updated (B7, B49).
    pub(crate) fn set_layout_mode(&self, mode: crate::viewer_state::LayoutMode) {
        crate::rendering::apply_layout_mode(self, mode);
        // Em modo fit, o layout novo pode pedir outra escala
        // (duas páginas dividem a largura).
        crate::navigation::refit_if_needed(self, crate::navigation::RefitAnchor::PreservePoint);
        self.notify_state_changed();
    }

    /// Preferência de layout padrão mudou: vale já para as abas
    /// abertas (e a vista lembrada delas é regravada pelo fluxo
    /// normal), não só para o próximo documento. Sem isto, mudar
    /// nas Preferências parecia não fazer nada.
    pub(crate) fn apply_layout_to_all_tabs(&self, mode: crate::viewer_state::LayoutMode) {
        let controllers = self
            .services
            .tab_manager
            .upgrade()
            .map(|manager| manager.borrow().all_controllers())
            .filter(|controllers| !controllers.is_empty());
        match controllers {
            Some(controllers) => {
                for controller in controllers {
                    if controller.runtime.state.borrow().path.is_some() {
                        controller.set_layout_mode(mode);
                    }
                }
            }
            None => self.set_layout_mode(mode),
        }
    }

    /// Ajuste padrão mudou nas Preferências: aplica já nas abas
    /// abertas (manual = tamanho real, 100%).
    pub(crate) fn apply_zoom_mode_to_all_tabs(&self, mode: ZoomMode) {
        let controllers = self
            .services
            .tab_manager
            .upgrade()
            .map(|manager| manager.borrow().all_controllers())
            .filter(|controllers| !controllers.is_empty());
        let apply = |controller: &ViewerController| {
            if controller.runtime.state.borrow().path.is_none() {
                return;
            }
            match mode {
                ZoomMode::FitWidth => controller.fit_width(),
                ZoomMode::FitPage => controller.fit_page(),
                ZoomMode::Manual => controller.set_zoom(1.0),
            }
        };
        match controllers {
            Some(controllers) => controllers.iter().for_each(|c| apply(c)),
            None => apply(self),
        }
    }

    pub(crate) fn fit_width(&self) {
        self.cancel_pending_zoom();
        fit_width(self);
        self.notify_state_changed();
    }

    pub(crate) fn fit_page(&self) {
        self.cancel_pending_zoom();
        fit_page(self);
        self.notify_state_changed();
    }

    pub(crate) fn request_render(&self, path: PathBuf, page_index: i32, scale: f64, rotation: i32) {
        request_render(self, path, page_index, scale, rotation);
    }

    pub(crate) fn request_render_with_viewport(
        &self,
        path: PathBuf,
        page_index: i32,
        scale: f64,
        rotation: i32,
        viewport: Option<(i32, i32)>,
    ) {
        request_render_with_viewport(self, path, page_index, scale, rotation, viewport);
    }

    pub(crate) fn present_page(&self, page: RenderedPage) {
        present_page(self, page);
        self.notify_state_changed();
    }

    pub(crate) fn schedule_prefetch(
        &self,
        path: PathBuf,
        page_index: i32,
        page_count: i32,
        scale: f64,
        generation: u64,
        rotation: i32,
    ) {
        schedule_prefetch(
            self, path, page_index, page_count, scale, generation, rotation,
        );
    }

    pub(crate) fn show_document_properties(&self) {
        let Some(path) = self.runtime.state.borrow().path.clone() else {
            self.show_toast(&crate::i18n::tr(
                "Open a PDF before viewing its properties.",
            ));
            return;
        };
        self.show_routine_status(&crate::i18n::tr("Reading PDF properties…"));
        // Pelo serviço (cacheado no documento aberto); a resposta
        // acorda a interface por evento, sem timer de espera. Dono
        // próprio para não colidir com o painel de propriedades.
        let owner = next_controller_id();
        let receiver: crate::ui_dispatch::ReplyReceiver<Vec<(String, String)>> =
            Rc::new(RefCell::new(None));
        let receiver_slot = receiver.clone();
        let weak_window = self.chrome.window.downgrade();
        let poppler = self.services.poppler.clone();
        let token = crate::ui_dispatch::register(Rc::new(move || {
            let result = receiver_slot.borrow().as_ref().map(|rx| rx.try_recv());
            match result {
                Some(Ok(Ok(properties))) => {
                    // Dono de uso único: desregistra ao terminar,
                    // senão cada clique vazava um dono no serviço.
                    poppler.unregister_owner(owner);
                    if let Some(window) = weak_window.upgrade() {
                        let dialog = build_document_properties_dialog(&window, &properties);
                        dialog.present();
                    }
                    false
                }
                Some(Ok(Err(error))) => {
                    poppler.unregister_owner(owner);
                    if let Some(window) = weak_window.upgrade() {
                        crate::dialogs::show_error_dialog(
                            &window,
                            &crate::i18n::tr("Properties"),
                            &crate::i18n::trf(
                                "Could not read the properties: {error}",
                                &[("error", error.to_string())],
                            ),
                        );
                    }
                    false
                }
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    poppler.unregister_owner(owner);
                    if let Some(window) = weak_window.upgrade() {
                        crate::dialogs::show_error_dialog(
                            &window,
                            &crate::i18n::tr("Properties"),
                            &crate::i18n::tr(
                                "Reading the properties was interrupted before it finished.",
                            ),
                        );
                    }
                    false
                }
                _ => true,
            }
        }));
        let rx =
            self.services
                .poppler
                .properties(owner, 1, path, crate::ui_dispatch::wake_fn(token));
        *receiver.borrow_mut() = Some(rx);
    }

    pub(crate) fn submit_print(&self) {
        self.submit_print_inner(None);
    }

    /// Imprimir a partir do clique direito: o diálogo abre com
    /// a página onde o clique foi pré-selecionada, sem navegar
    /// até ela nem mudar a página atual da tela.
    pub(crate) fn submit_print_page(&self, page_index: i32) {
        self.submit_print_inner(Some(page_index));
    }

    fn submit_print_inner(&self, clicked_page_index: Option<i32>) {
        // Sem documento aberto não há o que imprimir.
        if self.runtime.state.borrow().path.is_none() {
            // Sem documento: feedback claro e visível (Ctrl+P no
            // estado vazio não pode ser um nada silencioso).
            self.show_toast(&crate::i18n::tr("Open a PDF before printing."));
            self.show_status(&crate::i18n::tr("Open a PDF before printing."));
            return;
        }
        if let Some(controller) = self.runtime.weak_self.borrow().upgrade() {
            match clicked_page_index {
                Some(page_index) => {
                    crate::print_dialog::show_print_options_dialog_on_page(&controller, page_index)
                }
                None => crate::print_dialog::show_print_options_dialog(&controller),
            }
        }
    }

    /// Envia um trabalho ao serviço de impressão e registra o que
    /// esperar do resultado (passada do manual, salvar como PDF ou
    /// impressão comum). Enquanto houver trabalho, o botão da
    /// impressora vira o botão de cancelar de verdade.
    pub(crate) fn submit_print_job(
        &self,
        options: PrintOptions,
        expectation: PrintExpectation,
    ) -> Result<(), String> {
        let Some(path) = self.runtime.state.borrow().path.clone() else {
            return Err(crate::i18n::tr("Open a PDF before printing."));
        };
        let status = print_sending_status(&options);
        self.services
            .printer
            .submit_for_owner(self.runtime.id, path, options)?;
        // O resultado só é coletado na drenagem na thread da
        // interface, então registrar depois do envio é seguro:
        // nenhum resultado pode ser tratado antes desta linha.
        self.runtime
            .print_expectations
            .borrow_mut()
            .push_back(expectation);
        self.sync_print_button();
        self.set_print_spinner(true);
        self.show_status(&status);
        // O resultado acorda a interface por evento quando chegar.
        self.ensure_drain_scheduled();
        Ok(())
    }

    /// Cancela o trabalho de impressão em andamento, se houver:
    /// para a renderização/envio local e, se o trabalho já entrou
    /// na fila do CUPS, cancela lá também pelo identificador.
    pub(crate) fn cancel_print(&self) {
        if self.services.printer.cancel_current() {
            self.show_status(&crate::i18n::tr("Cancelling printing…"));
        } else {
            self.show_toast(&crate::i18n::tr("No printing in progress."));
        }
    }

    /// Restaura o botão de imprimir quando não resta trabalho
    /// ativo. Com outro trabalho ainda na fila, o botão continua
    /// sendo o de cancelar — o ícone não mente sobre o estado.
    pub(crate) fn finish_print_job(&self) {
        if self.services.printer.has_active_job_for(self.runtime.id) {
            return;
        }
        self.set_print_spinner(false);
        self.sync_print_button();
    }

    pub(crate) fn show_error(&self, error: RenderError) {
        if error.generation == self.runtime.state.borrow().generation {
            {
                let mut state = self.runtime.state.borrow_mut();
                state.request_started = None;
                state.request_timeout_notified = false;
            }
            self.release_first_page();
            if self.runtime.state.borrow().page_count <= 0 {
                self.widgets.page_indicator.set_visible_child_name("empty");
                self.widgets.page_entry.set_sensitive(false);
                self.set_page_total("–");
            }
            self.set_render_spinner(false);
            let message = crate::i18n::trf(
                "Could not display the page: {message}",
                &[("message", error.message.clone())],
            );
            if self.runtime.state.borrow().page_count <= 0 {
                // Nem a primeira página abriu: erro sério, em diálogo.
                self.show_error_dialog(&crate::i18n::tr("Could not open the PDF"), &message);
            } else {
                self.show_toast(&message);
            }
            self.show_status(&message);
        }
    }

    pub(crate) fn drain_events(&self) {
        drain_events(self);
    }

    pub(crate) fn search_current_page(&self) {
        search_current_page(self);
        self.notify_state_changed();
    }

    pub(crate) fn search_current_page_debounced(&self) {
        let generation = self
            .runtime
            .search_debounce_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let weak = self.runtime.weak_self.borrow().clone();
        let debounce_generation = self.runtime.search_debounce_generation.clone();
        gtk::glib::timeout_add_local(Duration::from_millis(250), move || {
            if debounce_generation.load(std::sync::atomic::Ordering::Relaxed) != generation {
                return gtk::glib::ControlFlow::Break;
            }
            if let Some(controller) = weak.upgrade() {
                controller.search_current_page();
            }
            gtk::glib::ControlFlow::Break
        });
    }

    /// Enter no campo de página: pula na hora para o número
    /// digitado (preso no intervalo do documento). Texto
    /// inválido/vazio volta ao número atual sem pular. Nos dois
    /// casos o foco sai do campo para as setas voltarem a rolar
    /// a página — e sai antes de sincronizar o campo, que não
    /// sobrescreve texto em edição.
    pub(crate) fn jump_to_typed_page(&self) {
        let (current, page_count) = {
            let state = self.runtime.state.borrow();
            (state.page_index, state.page_count)
        };
        let target = typed_page_target(&self.widgets.page_entry.text(), page_count);
        self.widgets.area.grab_focus();
        match target {
            Some(page_index) => {
                self.set_page_entry_value(page_index + 1);
                if page_index != current {
                    self.navigate_to(page_index);
                }
            }
            None => self.set_page_entry_value(current + 1),
        }
        self.notify_state_changed();
    }

    /// Esc no campo de página: cancela a edição, volta ao número
    /// atual e devolve o foco à página.
    pub(crate) fn cancel_typed_page(&self) {
        let current = self.runtime.state.borrow().page_index;
        self.widgets.area.grab_focus();
        self.set_page_entry_value(current + 1);
    }

    pub(crate) fn focus_global_search_result(&self, index: usize) {
        let (
            target_page,
            target_rect,
            page_highlights,
            page_match_index,
            total,
            current_page,
            scale,
        ) = {
            let state = self.runtime.state.borrow();
            let total = state.search_results.len();
            if total == 0 {
                self.show_status(&crate::i18n::tr("No matches found in this document."));
                return;
            }
            let normalized_index = index % total;
            let selected = state.search_results[normalized_index].clone();
            let page_highlights = state
                .search_results
                .iter()
                .filter(|entry| entry.page_index == selected.page_index)
                .map(|entry| entry.rect)
                .collect::<Vec<_>>();
            let (page_highlights, page_match_index) = if state.search_highlight_all {
                let selected_index = page_highlights
                    .iter()
                    .position(|rect| *rect == selected.rect)
                    .unwrap_or(0);
                (page_highlights, selected_index)
            } else {
                (vec![selected.rect], 0)
            };
            (
                selected.page_index,
                selected.rect,
                page_highlights,
                page_match_index,
                total,
                state.page_index,
                state.scale,
            )
        };

        if current_page != target_page {
            self.navigate_to(target_page);
        }
        // A página alvo pode já ter sido apresentada de forma síncrona
        // (veio do cache): nesse caso nenhuma apresentação futura vai
        // consumir um retângulo pendente, então a rolagem até a
        // ocorrência acontece agora. Só fica pendente quando uma
        // renderização está de fato em andamento.
        let render_in_flight =
            current_page != target_page && self.runtime.state.borrow().request_started.is_some();
        {
            let mut state = self.runtime.state.borrow_mut();
            state.search_global_index = index % total;
            state.search_highlights = page_highlights;
            state.search_index = page_match_index;
            state.pending_search_rect = render_in_flight.then_some((target_page, target_rect));
        }
        if !render_in_flight {
            // Altura/escala frescas: a navegação pelo cache pode ter
            // atualizado as duas (metadados da página alvo, reajuste).
            let scale = if current_page == target_page {
                scale
            } else {
                self.runtime.state.borrow().scale
            };
            self.scroll_to_search_match(target_page, target_rect, scale);
        }

        let state = self.runtime.state.borrow();
        self.set_search_count_label(&crate::i18n::trf(
            "{current} of {total}",
            &[
                ("current", (state.search_global_index + 1).to_string()),
                ("total", total.to_string()),
            ],
        ));
        self.show_status(&crate::i18n::trf(
            "Match {current} of {total} in the document (page {page}).",
            &[
                ("current", (state.search_global_index + 1).to_string()),
                ("total", total.to_string()),
                ("page", (target_page + 1).to_string()),
            ],
        ));
        self.widgets.area.queue_draw();
        self.notify_state_changed();
    }

    pub(crate) fn scroll_to_search_match(
        &self,
        page_index: i32,
        rect: (f64, f64, f64, f64),
        scale: f64,
    ) {
        // No modo contínuo o canvas empilha todas as páginas: a
        // posição da ocorrência é o topo da página dela mais o
        // deslocamento dentro da página. Sem o topo, a rolagem ia
        // para perto do início do documento (página 1 em branco no
        // canvas, indicador e miniatura na página da ocorrência).
        let page_top = if self.runtime.state.borrow().layout_mode
            == crate::viewer_state::LayoutMode::Continuous
        {
            self.continuous_geometry(scale).page_top(page_index)
        } else {
            0.0
        };
        // Tamanho na orientação do PDF + rotação do usuário: a
        // rolagem mira a ocorrência girada, igual ao destaque.
        let page_size =
            crate::page_paint::unrotated_page_size(self, page_index).unwrap_or((612.0, 792.0));
        let rotation = self.runtime.state.borrow().rotation;
        let target = search_scroll_target(rect, page_size, rotation, scale, page_top);
        let adjustment = self.widgets.scrolled.vadjustment();
        let lower = adjustment.lower();
        let max_value = (adjustment.upper() - adjustment.page_size()).max(lower);
        self.set_scroll_value_programmatic((target - 64.0).clamp(lower, max_value));
        // A rolagem programática não passa pelo handler de rolagem do
        // usuário: pedir as páginas que ficaram visíveis, senão as
        // vizinhas da ocorrência ficam como placeholder em branco.
        request_visible_continuous_pages(self);
    }

    /// Enter na barra de busca: com ocorrências do texto atual,
    /// anda para a próxima (Shift+Enter, para a anterior),
    /// circulando — sem refazer a busca, que voltaria à primeira.
    /// Texto novo ou ainda sem resultado: busca. Campo vazio:
    /// nada acontece, a barra continua aberta.
    pub(crate) fn search_enter(&self, previous: bool) {
        let query = self.widgets.search_entry.text().trim().to_string();
        if query.is_empty() {
            return;
        }
        let already_searched = {
            let state = self.runtime.state.borrow();
            !state.search_results.is_empty() && state.search_query == query
        };
        if already_searched {
            if previous {
                self.search_previous_match();
            } else {
                self.search_next_match();
            }
        } else {
            self.search_current_page();
        }
    }

    pub(crate) fn search_next_match(&self) {
        let total = self.runtime.state.borrow().search_results.len();
        if total == 0 {
            // F3 sem busca feita: abre a barra (ou busca o texto
            // já digitado) em vez de só dizer que não há ocorrência.
            if self.widgets.search_entry.text().trim().is_empty() {
                self.show_search();
            } else {
                self.show_search();
                self.search_current_page();
            }
            return;
        }
        let next_index = {
            let state = self.runtime.state.borrow();
            crate::viewer_state::next_search_index(state.search_global_index, total, 1)
        };
        self.focus_global_search_result(next_index);
    }

    pub(crate) fn search_previous_match(&self) {
        let total = self.runtime.state.borrow().search_results.len();
        if total == 0 {
            if self.widgets.search_entry.text().trim().is_empty() {
                self.show_search();
            } else {
                self.show_search();
                self.search_current_page();
            }
            return;
        }
        let previous_index = {
            let state = self.runtime.state.borrow();
            crate::viewer_state::next_search_index(state.search_global_index, total, -1)
        };
        self.focus_global_search_result(previous_index);
    }
}

/// Página (índice 0) do número digitado no campo, presa ao
/// intervalo do documento. Vazio, texto ou documento sem páginas
/// devolve None: quem chama volta ao número atual sem pular.
/// Largura do campo de página em caracteres: os dígitos do
/// total (102 páginas = 3), sem sobrar o espaço dos antigos
/// botões −/+. Piso de 2 para documento curto não espremer o
/// número, teto de 6. Barra flexível, decisão de produto.
fn page_entry_width_chars(page_count: i32) -> i32 {
    let digits = page_count.max(1).to_string().len() as i32;
    digits.clamp(2, 6)
}

fn typed_page_target(text: &str, page_count: i32) -> Option<i32> {
    if page_count <= 0 {
        return None;
    }
    let typed: i64 = text.trim().parse().ok()?;
    Some((typed.clamp(1, i64::from(page_count)) - 1) as i32)
}

/// Posição vertical (px) do topo da ocorrência no canvas.
/// `page_top` é o topo da página da ocorrência no modo contínuo
/// (0 nos demais modos, onde o canvas mostra uma página por vez).
fn search_scroll_target(
    rect: (f64, f64, f64, f64),
    page_size: (f64, f64),
    rotation: i32,
    scale: f64,
    page_top: f64,
) -> f64 {
    let displayed =
        crate::layout::search_highlight_rects(page_size, rotation, false, scale, &[rect]);
    let y_top = displayed.first().map(|rect| rect.1).unwrap_or(0.0);
    page_top + y_top.max(0.0)
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn page_entry_width_follows_total_digits() {
        assert_eq!(page_entry_width_chars(0), 2);
        assert_eq!(page_entry_width_chars(9), 2);
        assert_eq!(page_entry_width_chars(65), 2);
        assert_eq!(page_entry_width_chars(102), 3);
        assert_eq!(page_entry_width_chars(477), 3);
        assert_eq!(page_entry_width_chars(12_345), 5);
    }

    #[test]
    fn typed_page_number_jumps_and_clamps() {
        assert_eq!(typed_page_target("12", 65), Some(11));
        assert_eq!(typed_page_target(" 3 ", 65), Some(2));
        // Fora do intervalo prende no limite, sem quebrar.
        assert_eq!(typed_page_target("999", 65), Some(64));
        assert_eq!(typed_page_target("0", 65), Some(0));
        assert_eq!(typed_page_target("-5", 65), Some(0));
        // Inválido/vazio não pula.
        assert_eq!(typed_page_target("", 65), None);
        assert_eq!(typed_page_target("abc", 65), None);
        assert_eq!(typed_page_target("12a", 65), None);
        assert_eq!(typed_page_target("12", 0), None);
    }

    #[test]
    fn recent_documents_are_kept_unique_and_recent_first() {
        let paths = vec![
            PathBuf::from("/tmp/alpha.pdf"),
            PathBuf::from("/tmp/beta.pdf"),
            PathBuf::from("/tmp/alpha.pdf"),
            PathBuf::from("/tmp/gamma.pdf"),
        ];
        assert_eq!(
            normalize_recent_paths(paths),
            vec![
                PathBuf::from("/tmp/alpha.pdf"),
                PathBuf::from("/tmp/beta.pdf"),
                PathBuf::from("/tmp/gamma.pdf"),
            ]
        );
    }

    #[test]
    fn key_shortcuts_map_to_navigation_and_zoom_actions() {
        assert_eq!(resolve_key_action("PageDown", 0), Some(KeyAction::NextPage));
        assert_eq!(
            resolve_key_action("PageUp", 0),
            Some(KeyAction::PreviousPage)
        );
        assert_eq!(resolve_key_action("plus", 0), Some(KeyAction::ZoomIn));
        assert_eq!(resolve_key_action("minus", 0), Some(KeyAction::ZoomOut));
        assert_eq!(resolve_key_action("f", 0), Some(KeyAction::FitWidth));
        assert_eq!(resolve_key_action("F11", 0), None);
        assert_eq!(resolve_key_action("F5", 0), None);
        assert_eq!(
            resolve_key_action("f", gtk::gdk::ModifierType::CONTROL_MASK.bits()),
            Some(KeyAction::FocusSearch)
        );
        assert_eq!(
            resolve_key_action("o", gtk::gdk::ModifierType::CONTROL_MASK.bits()),
            Some(KeyAction::OpenFile)
        );
    }

    #[test]
    fn render_request_state_clamps_scale_and_normalizes_rotation() {
        let mut state = ViewerState {
            page_count: 10,
            page_index: 1,
            scale: 0.05,
            rotation: 270,
            ..ViewerState::default()
        };
        let result = apply_render_request(
            &mut state,
            Some(PathBuf::from("/tmp/example.pdf")),
            8,
            5.2,
            450,
        );
        assert_eq!(
            result,
            Some((PathBuf::from("/tmp/example.pdf"), 8, 4.0, 90))
        );
        assert_eq!(state.page_index, 8);
        assert_eq!(state.scale, 4.0);
        assert_eq!(state.rotation, 90);
    }

    #[test]
    fn last_directory_persists_for_the_current_user() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-last-dir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = base.join("home");
        let documents = home.join("Documents");
        let _ = fs::create_dir_all(&documents);
        remember_last_directory_for_home(&home, &documents);
        assert_eq!(last_directory_for_home(&home), Some(documents));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn newest_valid_recent_document_is_restored_first() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-resume-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&base);
        let newest = base.join("newest.pdf");
        let older = base.join("older.pdf");
        fs::write(&newest, b"pdf").expect("newest pdf file should be created");
        fs::write(&older, b"pdf").expect("older pdf file should be created");
        assert_eq!(
            newest_valid_recent_document(&[newest.clone(), older.clone()]),
            Some(newest)
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn selected_pdf_files_are_extracted_from_a_list_model() {
        let files = gio::ListStore::new::<gio::File>();
        files.append(&gio::File::for_path("/tmp/alpha.pdf"));
        files.append(&gio::File::for_path("/tmp/beta.txt"));
        files.append(&gio::File::for_path("/tmp/gamma.pdf"));
        assert_eq!(
            crate::document_actions::selected_pdf_paths(files.upcast_ref::<gio::ListModel>()),
            vec![
                PathBuf::from("/tmp/alpha.pdf"),
                PathBuf::from("/tmp/gamma.pdf")
            ]
        );
    }

    #[test]
    fn page_dimensions_swap_for_90_degree_rotation() {
        assert_eq!(
            crate::engine::rotated_page_dimensions(612.0, 792.0, 90),
            (792.0, 612.0)
        );
        assert_eq!(
            crate::engine::rotated_page_dimensions(612.0, 792.0, 270),
            (792.0, 612.0)
        );
        assert_eq!(
            crate::engine::rotated_page_dimensions(612.0, 792.0, 180),
            (612.0, 792.0)
        );
    }

    #[test]
    fn search_scroll_target_converts_from_pdf_to_cairo_space() {
        assert_eq!(
            super::search_scroll_target((10.0, 20.0, 50.0, 30.0), (200.0, 100.0), 0, 1.0, 0.0),
            70.0
        );
    }

    #[test]
    fn search_scroll_target_includes_continuous_page_top() {
        // Regressão: no modo contínuo, buscar a partir da página 6
        // rolava só o deslocamento dentro da página e o canvas ia
        // para o início do documento. O alvo tem que somar o topo
        // da página da ocorrência no canvas empilhado.
        let sizes = [(612.0, 792.0); 10];
        let page_top = crate::layout::continuous_page_top_for_sizes(5, &sizes, 792.0, 10, 0.5, 0);
        // Ocorrência no cabeçalho da página 6 (topo dela, em pontos).
        let target = super::search_scroll_target(
            (60.0, 750.0, 120.0, 760.0),
            (612.0, 792.0),
            0,
            0.5,
            page_top,
        );
        assert_eq!(target, page_top + 16.0);
        assert!(target > page_top);
    }

    #[test]
    fn ctrl_scroll_zoom_steps_in_the_expected_direction() {
        use gtk4::gdk::ModifierType;
        assert_eq!(
            crate::navigation::scroll_zoom_step(-1.0, ModifierType::CONTROL_MASK),
            0.05
        );
        assert_eq!(
            crate::navigation::scroll_zoom_step(1.0, ModifierType::CONTROL_MASK),
            -0.05
        );
        assert_eq!(
            crate::navigation::scroll_zoom_step(-1.0, ModifierType::SHIFT_MASK),
            0.0
        );
    }

    #[test]
    fn window_geometry_persists_between_sessions() {
        let base = std::env::temp_dir().join(format!(
            "bigpdfview-window-size-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = base.join("home");
        let _ = fs::create_dir_all(&home);
        remember_window_geometry_for_home(&home, 1200, 780);
        assert_eq!(last_window_geometry_for_home(&home), Some((1200, 780)));
        let _ = fs::remove_dir_all(&base);
    }
}

pub(crate) fn build_ui(app: &adw::Application) -> Option<Rc<ViewerController>> {
    crate::window::build_ui(app)
}

pub(crate) fn create_document_controller(
    params: DocumentControllerParams<'_>,
) -> Rc<ViewerController> {
    crate::window::create_document_controller(params)
}

pub fn run() {
    let app = adw::Application::builder()
        .application_id("io.bigpdfview.BigPDFView")
        .build();
    // Ícones Tabler embutidos: registrados antes de qualquer janela,
    // para o tema nunca mostrar ícone quebrado ou de outro tema.
    register_bundled_icons();
    app.connect_startup(|_| {
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::IconTheme::for_display(&display)
                .add_resource_path("/io/bigpdfview/BigPDFView/icons");
        }
        crate::session::with_current_app_settings(|settings| apply_theme(&settings.theme))
    });
    app.set_flags(gio::ApplicationFlags::HANDLES_OPEN);
    let controller_slot = Rc::new(RefCell::new(None::<Rc<ViewerController>>));
    let activate_slot = Rc::clone(&controller_slot);
    app.connect_activate(move |app| {
        if activate_slot.borrow().is_none() {
            if let Some(controller) = build_ui(app) {
                *activate_slot.borrow_mut() = Some(controller);
            }
        } else if let Some(window) = app.active_window() {
            window.present();
        }
    });
    app.connect_open(move |app, files, _hint| {
        if controller_slot.borrow().is_none() {
            if let Some(controller) = build_ui(app) {
                *controller_slot.borrow_mut() = Some(controller);
            }
        }
        let Some(controller) = controller_slot.borrow().clone() else {
            return;
        };
        let Some(tab_manager) = controller.services.tab_manager.upgrade() else {
            controller.show_error_dialog(
                &crate::i18n::tr("Could not open the PDF"),
                &crate::i18n::tr("The tab manager is not available."),
            );
            return;
        };
        // Erros de abertura pela linha de comando/gerenciador de
        // arquivos são diálogo visível — antes iam para uma barra de
        // status que, sem aba, nem está na janela (tela branca).
        let mut open_errors: Vec<String> = Vec::new();
        for file in files {
            let Some(path) = file.path() else {
                open_errors.push(crate::i18n::tr("Only local PDF files are accepted."));
                continue;
            };
            if !path
                .extension()
                .is_some_and(|extension| extension.as_encoded_bytes().eq_ignore_ascii_case(b"pdf"))
            {
                open_errors.push(crate::i18n::trf(
                    "Only PDF files are accepted: {path}",
                    &[("path", path.display().to_string())],
                ));
                continue;
            }
            if tab_manager.borrow().has_open_path(&path) {
                // Já aberto: vai para a aba dele, não só avisa.
                tab_manager.borrow().activate_path(&path);
                controller.show_toast(&crate::i18n::tr("The document is already open."));
                continue;
            }
            if let Err(error) = crate::document_actions::open_document_in_new_tab(
                &OpenDocumentContext {
                    poppler: controller.services.poppler.clone(),
                    printer: controller.services.printer.clone(),
                    app: controller.chrome.app.clone(),
                    window: controller.chrome.window.clone(),
                    tab_manager: tab_manager.clone(),
                    title_label: controller.chrome.title.clone(),
                    print_button: controller.chrome.print_button.clone(),
                    toolbar_host: controller.chrome.toolbar_host.clone(),
                    search_host: controller.chrome.search_host.clone(),
                    toast_overlay: controller.chrome.toast_overlay.clone(),
                },
                path.clone(),
            ) {
                open_errors.push(format!("{}: {error}", path.display()));
            }
        }
        if !open_errors.is_empty() {
            controller.show_error_dialog(
                &crate::i18n::tr("Could not open the PDF"),
                &open_errors.join("\n"),
            );
        }
        // Abrir pelo gerenciador de arquivos traz o programa para a
        // frente, na aba certa (nova ou a que já tinha o documento).
        if let Some(window) = app.active_window() {
            window.present();
        } else {
            controller.chrome.window.present();
        }
    });
    app.run();
}

fn register_bundled_icons() {
    let bytes = gtk::glib::Bytes::from_static(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/bigpdfview.gresource"
    )));
    if let Ok(resource) = gtk::gio::Resource::from_data(&bytes) {
        gtk::gio::resources_register(&resource);
    }
}

pub(crate) fn apply_theme(theme: &str) {
    let scheme = match theme {
        "light" => adw::ColorScheme::ForceLight,
        "dark" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    };
    adw::StyleManager::default().set_color_scheme(scheme);
}

pub(crate) fn new_worker_pair() -> Result<(Arc<PopplerService>, Rc<PrintService>), String> {
    let poppler = PopplerService::global();
    let printer = PrintService::new().map(Rc::new).map_err(|error| {
        crate::i18n::trf(
            "Printing could not start. Restart the program and try again.",
            &[("error", error.to_string())],
        )
    })?;
    Ok((poppler, printer))
}
