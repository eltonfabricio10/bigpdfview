//! Construção de uma aba: montagem do controlador a partir dos
//! widgets (`tab_toolbar`/`tab_page`) e ligação dos eventos
//! (`tab_wire`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gtk4 as gtk;

use crate::app::ViewerController;
use crate::cache::LruCache;
use crate::page_view::PageView;
use crate::tab_page::{build_page_part, PagePart};
use crate::tab_toolbar::{build_toolbar_part, ToolbarPart};
use crate::tab_wire::{wire_dispatch_and_page, wire_keyboard, wire_scroll, wire_toolbar_buttons};
use crate::viewer_state::{LayoutMode, ViewerState, DEFAULT_ZOOM};
use crate::window::DocumentControllerParams;

/// Widgets de uma aba antes de virar controlador.
pub(crate) struct TabWidgetsParts {
    pub(crate) root: gtk::Box,
    pub(crate) toolbar: gtk::Box,
    pub(crate) previous_button: gtk::Button,
    pub(crate) page_spin: gtk::SpinButton,
    pub(crate) page_indicator: gtk::Stack,
    pub(crate) page_total: gtk::Label,
    pub(crate) next_button: gtk::Button,
    pub(crate) search_open_button: gtk::Button,
    pub(crate) search_entry: gtk::SearchEntry,
    pub(crate) search_button: gtk::Button,
    pub(crate) prev_match: gtk::Button,
    pub(crate) next_match: gtk::Button,
    pub(crate) search_case_sensitive: gtk::CheckButton,
    pub(crate) search_whole_words: gtk::CheckButton,
    pub(crate) search_highlight_all: gtk::CheckButton,
    pub(crate) zoom_out: gtk::Button,
    pub(crate) zoom_button: gtk::MenuButton,
    pub(crate) zoom_menu_box: gtk::Box,
    pub(crate) zoom_in: gtk::Button,
    pub(crate) fit_width: gtk::Button,
    pub(crate) fit_page: gtk::Button,
    pub(crate) layout_toggle: gtk::Button,
    pub(crate) rotate_left: gtk::Button,
    pub(crate) rotate_right: gtk::Button,
    pub(crate) close_search_button: gtk::Button,
    pub(crate) search_count_label: gtk::Label,
    pub(crate) search_bar: gtk::Box,
    pub(crate) drawing_area: PageView,
    pub(crate) scrolled: gtk::ScrolledWindow,
    pub(crate) ocr_banner: gtk::Box,
    pub(crate) ocr_banner_label: gtk::Label,
    pub(crate) ocr_banner_button: gtk::Button,
    pub(crate) ocr_banner_dismiss: gtk::Button,
    pub(crate) status: gtk::Label,
    pub(crate) status_spinner: gtk::Spinner,
    pub(crate) opening_cancel_button: gtk::Button,
}

pub(crate) fn create_document_controller(
    params: DocumentControllerParams<'_>,
) -> Rc<ViewerController> {
    let DocumentControllerParams {
        app,
        window,
        poppler,
        printer,
        tab_manager,
        initial_path,
        title,
        print_button,
        toolbar_host,
        search_host,
        toast_overlay,
    } = params;
    let widgets = build_tab_widgets();
    let TabWidgetsParts {
        root,
        toolbar,
        previous_button,
        page_spin,
        page_indicator,
        page_total,
        next_button,
        search_open_button: _,
        search_entry,
        search_button: _,
        prev_match,
        next_match,
        search_case_sensitive,
        search_whole_words,
        search_highlight_all,
        zoom_out: _,
        zoom_button,
        zoom_menu_box: _,
        zoom_in: _,
        fit_width,
        fit_page,
        layout_toggle,
        rotate_left: _,
        rotate_right: _,
        close_search_button: _,
        search_count_label,
        search_bar,
        drawing_area,
        scrolled,
        ocr_banner,
        ocr_banner_label,
        ocr_banner_button,
        ocr_banner_dismiss,
        status,
        status_spinner,
        opening_cancel_button,
    } = widgets.clone_parts();
    let controller = Rc::new(ViewerController {
        chrome: crate::app::WindowChrome {
            app: app.clone(),
            window: window.clone(),
            title,
            print_button,
            toolbar_host: toolbar_host.clone(),
            search_host: search_host.clone(),
            toast_overlay,
        },
        services: crate::app::SharedServices {
            tab_manager: Rc::downgrade(&tab_manager),
            poppler: poppler.clone(),
            printer: printer.clone(),
        },
        widgets: crate::app::TabWidgets {
            area: drawing_area.clone(),
            scrolled,
            previous_button: previous_button.clone(),
            page_spin,
            page_indicator,
            page_total,
            next_button: next_button.clone(),
            layout_toggle: layout_toggle.clone(),
            fit_width_button: fit_width.clone(),
            fit_page_button: fit_page.clone(),
            zoom_button: zoom_button.clone(),
            zoom_preset_buttons: Rc::new(RefCell::new(Vec::new())),
            search_entry,
            search_case_sensitive: search_case_sensitive.clone(),
            search_whole_words: search_whole_words.clone(),
            search_highlight_all: search_highlight_all.clone(),
            search_previous_button: prev_match.clone(),
            search_next_button: next_match.clone(),
            search_count_label: search_count_label.clone(),
            status,
            status_spinner,
            toolbar: toolbar.clone(),
            search_bar: search_bar.clone(),
            root: root.clone(),
            ocr_banner: ocr_banner.clone(),
            ocr_banner_label,
            ocr_banner_button: ocr_banner_button.clone(),
            ocr_banner_dismiss: ocr_banner_dismiss.clone(),
            opening_cancel_button: opening_cancel_button.clone(),
        },
        runtime: crate::app::TabRuntime {
            state: Rc::new(RefCell::new(ViewerState {
                scale: DEFAULT_ZOOM,
                layout_mode: LayoutMode::SinglePage,
                ..ViewerState::default()
            })),
            cache: Rc::new(RefCell::new(LruCache::new(crate::app::CACHE_LIMIT_BYTES))),
            page_metadata: Rc::new(RefCell::new(HashMap::new())),
            page_image: Rc::new(RefCell::new(None)),
            page_image_charge: Rc::new(RefCell::new(None)),
            suppress_spin_events: Rc::new(Cell::new(false)),
            spinner_render_wait: Rc::new(Cell::new(false)),
            spinner_print_wait: Rc::new(Cell::new(false)),
            sticky_status_page: Rc::new(Cell::new(None)),
            state_change_hooks: Rc::new(RefCell::new(Vec::new())),
            shortcut_settings_hooks: Rc::new(RefCell::new(Vec::new())),
            search_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            event_receiver: Rc::new(RefCell::new(None)),
            dispatch_token: Rc::new(Cell::new(0)),
            id: crate::app::next_controller_id(),
            weak_self: RefCell::new(Weak::new()),
            pending_view_flush_scheduled: Rc::new(Cell::new(false)),
            search_in_flight: Rc::new(Cell::new(0)),
            page_sizes_in_flight: Rc::new(RefCell::new(None)),
            worker_restarted_at: Rc::new(RefCell::new(None)),
            pending_view: Rc::new(RefCell::new(None)),
            search_debounce_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            spin_debounce_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            first_page_pending: Rc::new(Cell::new(false)),
            suppress_scroll_sync: Rc::new(Cell::new(false)),
            prefetch_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            prefetch_scheduled: Rc::new(Cell::new(false)),
            zoom_pending_target: Rc::new(RefCell::new(None)),
            preview_scale: Rc::new(Cell::new(None)),
            device_scale: Rc::new(Cell::new(1.0)),
            geometry: Rc::new(RefCell::new(None)),
            zoom_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            print_expectations: Rc::new(RefCell::new(std::collections::VecDeque::new())),
            daily: Rc::new(RefCell::new(crate::daily_state::DailyState::default())),
            opening: Rc::new(RefCell::new(None)),
            password_pending: Rc::new(RefCell::new(None)),
        },
    });
    wire_dispatch_and_page(&controller, &widgets);
    wire_scroll(&controller);
    wire_keyboard(&controller, window, &app, &tab_manager);
    wire_toolbar_buttons(&controller, &widgets);
    if let Some(path) = initial_path {
        controller.open_document(path);
    }
    controller
}

impl TabWidgetsParts {
    /// Cópia dos handles (widgets GTK são handles baratos): a
    /// montagem consome uma cópia, a ligação usa a outra.
    fn clone_parts(&self) -> Self {
        Self {
            root: self.root.clone(),
            toolbar: self.toolbar.clone(),
            previous_button: self.previous_button.clone(),
            page_spin: self.page_spin.clone(),
            page_indicator: self.page_indicator.clone(),
            page_total: self.page_total.clone(),
            next_button: self.next_button.clone(),
            search_open_button: self.search_open_button.clone(),
            search_entry: self.search_entry.clone(),
            search_button: self.search_button.clone(),
            prev_match: self.prev_match.clone(),
            next_match: self.next_match.clone(),
            search_case_sensitive: self.search_case_sensitive.clone(),
            search_whole_words: self.search_whole_words.clone(),
            search_highlight_all: self.search_highlight_all.clone(),
            zoom_out: self.zoom_out.clone(),
            zoom_button: self.zoom_button.clone(),
            zoom_menu_box: self.zoom_menu_box.clone(),
            zoom_in: self.zoom_in.clone(),
            fit_width: self.fit_width.clone(),
            fit_page: self.fit_page.clone(),
            layout_toggle: self.layout_toggle.clone(),
            rotate_left: self.rotate_left.clone(),
            rotate_right: self.rotate_right.clone(),
            close_search_button: self.close_search_button.clone(),
            search_count_label: self.search_count_label.clone(),
            search_bar: self.search_bar.clone(),
            drawing_area: self.drawing_area.clone(),
            scrolled: self.scrolled.clone(),
            ocr_banner: self.ocr_banner.clone(),
            ocr_banner_label: self.ocr_banner_label.clone(),
            ocr_banner_button: self.ocr_banner_button.clone(),
            ocr_banner_dismiss: self.ocr_banner_dismiss.clone(),
            status: self.status.clone(),
            status_spinner: self.status_spinner.clone(),
            opening_cancel_button: self.opening_cancel_button.clone(),
        }
    }
}

/// Widgets da aba: barra, busca, página, banner de OCR e status.
fn build_tab_widgets() -> TabWidgetsParts {
    let toolbar = build_toolbar_part();
    let page = build_page_part(&toolbar.root);
    let ToolbarPart {
        root,
        toolbar,
        previous_button,
        page_spin,
        page_indicator,
        page_total,
        next_button,
        search_open_button,
        search_entry,
        search_button,
        prev_match,
        next_match,
        search_case_sensitive,
        search_whole_words,
        search_highlight_all,
        zoom_out,
        zoom_button,
        zoom_menu_box,
        zoom_in,
        fit_width,
        fit_page,
        layout_toggle,
        rotate_left,
        rotate_right,
        close_search_button,
        search_count_label,
        search_bar,
    } = toolbar;
    let PagePart {
        drawing_area,
        scrolled,
        ocr_banner,
        ocr_banner_label,
        ocr_banner_button,
        ocr_banner_dismiss,
        status,
        status_spinner,
        opening_cancel_button,
    } = page;
    TabWidgetsParts {
        root,
        toolbar,
        previous_button,
        page_spin,
        page_indicator,
        page_total,
        next_button,
        search_open_button,
        search_entry,
        search_button,
        prev_match,
        next_match,
        search_case_sensitive,
        search_whole_words,
        search_highlight_all,
        zoom_out,
        zoom_button,
        zoom_menu_box,
        zoom_in,
        fit_width,
        fit_page,
        layout_toggle,
        rotate_left,
        rotate_right,
        close_search_button,
        search_count_label,
        search_bar,
        drawing_area,
        scrolled,
        ocr_banner,
        ocr_banner_label,
        ocr_banner_button,
        ocr_banner_dismiss,
        status,
        status_spinner,
        opening_cancel_button,
    }
}
