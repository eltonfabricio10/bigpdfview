//! Widget da página: desenha por `snapshot()` (texturas da placa
//! de vídeo) em vez do `DrawingArea` com Cairo, que repintava a
//! página inteira a cada movimento de rolagem/zoom.
//!
//! O widget em si é enxuto: guarda o tamanho do conteúdo (o canvas
//! rolável, como o `DrawingArea` fazia) e chama a função de pintura
//! registrada pela janela, que mora em `page_paint`. Rolar só muda
//! a posição do widget na área rolável; a placa de vídeo compõe a
//! textura já pronta, sem trabalho novo por quadro.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{glib, Snapshot};

/// Função de pintura: recebe o snapshot e o tamanho alocado.
pub(crate) type PaintFn = Rc<dyn Fn(&Snapshot, i32, i32)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PageView {
        pub content_width: Cell<i32>,
        pub content_height: Cell<i32>,
        pub paint: RefCell<Option<PaintFn>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PageView {
        const NAME: &'static str = "BigPdfViewPageView";
        type Type = super::PageView;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for PageView {}

    impl WidgetImpl for PageView {
        fn measure(&self, orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let size = match orientation {
                gtk4::Orientation::Horizontal => self.content_width.get(),
                _ => self.content_height.get(),
            }
            .max(1);
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &Snapshot) {
            let widget = self.obj();
            // Clona a função antes de chamar: pintar pode mexer
            // no widget e não pode segurar o empréstimo.
            let paint = self.paint.borrow().clone();
            if let Some(paint) = paint {
                paint(snapshot, widget.width(), widget.height());
            }
        }
    }
}

glib::wrapper! {
    pub struct PageView(ObjectSubclass<imp::PageView>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for PageView {
    fn default() -> Self {
        Self::new()
    }
}

impl PageView {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    pub(crate) fn set_paint_fn(&self, paint: PaintFn) {
        *self.imp().paint.borrow_mut() = Some(paint);
    }

    pub(crate) fn content_width(&self) -> i32 {
        self.imp().content_width.get()
    }

    pub(crate) fn content_height(&self) -> i32 {
        self.imp().content_height.get()
    }

    pub(crate) fn set_content_width(&self, width: i32) {
        if self.imp().content_width.replace(width.max(1)) != width.max(1) {
            self.queue_resize();
        }
    }

    pub(crate) fn set_content_height(&self, height: i32) {
        if self.imp().content_height.replace(height.max(1)) != height.max(1) {
            self.queue_resize();
        }
    }
}
