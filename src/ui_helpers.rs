use gtk4 as gtk;
use gtk4::prelude::*;

/// Tamanho de exibição dos ícones: 24px, o tamanho nativo da
/// grade Tabler (24×24, traço de 2). A 20px o traço vira 1,67px
/// e todas as bordas caem em fração de pixel — o antialiasing
/// espalha cinza e o ícone parece embaçado (medido em captura
/// ampliada); a 16px é pior (1,33px). A 24px o traço é exatamente
/// 2px e as bordas retas caem na grade de pixels: nítido.
/// É a mesma regra do GNOME para simbólicos (desenhar na grade do
/// tamanho de exibição, traço de 2px, evitar tamanhos
/// intermediários). Não reduzir sem redesenhar na grade nova.
pub(crate) const ICON_PIXEL_SIZE: i32 = 24;

pub(crate) fn set_button_icon_size(button: &gtk::Button, size: i32) {
    if let Some(image) = button.child().and_then(|c| c.downcast::<gtk::Image>().ok()) {
        image.set_pixel_size(size);
    }
}

/// Fechar (×) pequeno e discreto das abas e dos cabeçalhos de
/// painel (pedido registrado: o de 24px era grande demais ali).
/// Ícone redesenhado na grade de 16px, botão de 20px — área de
/// clique ainda confortável, hover do tema pela classe `flat`.
pub(crate) fn small_close_button(tooltip: &str) -> gtk::Button {
    install_close_button_css();
    let button = gtk::Button::from_icon_name("bigpdfview-x-small-symbolic");
    set_button_icon_size(&button, 16);
    button.set_tooltip_text(Some(tooltip));
    button.set_has_frame(false);
    button.set_focus_on_click(false);
    button.add_css_class("flat");
    button.add_css_class("bigpdfview-close-button");
    button.set_size_request(20, 20);
    button.set_valign(gtk::Align::Center);
    button.set_cursor_from_name(Some("pointer"));
    button
}

fn install_close_button_css() {
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.replace(true) {
            return;
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(
            ".bigpdfview-close-button { min-width: 18px; min-height: 18px; \
               padding: 1px; border-radius: 9999px; }",
        );
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

/// Quadro de seção das Configurações com o título respirando:
/// o rótulo padrão do Frame nasce colado na borda esquerda
/// (apontamento de produto em "Visualização do documento"), então
/// o título é um rótulo próprio, alinhado com o conteúdo (16px)
/// e com respiro acima — entre a borda/seção anterior e o
/// título ele também estava colado (segundo apontamento dele).
pub(crate) fn section_frame(title: &str) -> gtk::Frame {
    let label = gtk::Label::new(Some(title));
    label.add_css_class("heading");
    label.set_margin_start(16);
    label.set_margin_end(8);
    label.set_margin_top(10);
    label.set_margin_bottom(2);
    let frame = gtk::Frame::new(None);
    frame.set_margin_top(6);
    frame.set_label_widget(Some(&label));
    frame
}

/// Marca visual de botão ativo (Largura/Página, percentual de
/// zoom clicado): fundo translúcido da cor de destaque, texto do
/// tema continua legível em claro e escuro. CSS instalado uma vez.
pub(crate) fn mark_active_button(button: &gtk::Button, active: bool) {
    install_active_button_css();
    if active {
        button.add_css_class("bigpdfview-active-button");
    } else {
        button.remove_css_class("bigpdfview-active-button");
    }
}

fn install_active_button_css() {
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.replace(true) {
            return;
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(
            "button.bigpdfview-active-button { \
               background-color: alpha(@accent_bg_color, 0.28); }",
        );
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

/// Botão de grupo segmentado compacto (percentuais de zoom no
/// menu Exibir): padding curto para o grupo ligado não comer a
/// largura do menu, como pediu o usuário. A marca do ativo
/// continua sendo mark_active_button.
pub(crate) fn segment_button(label: &str) -> gtk::Button {
    install_segment_button_css();
    let button = gtk::Button::with_label(label);
    button.add_css_class("bigpdfview-segment-button");
    button
}

fn install_segment_button_css() {
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.replace(true) {
            return;
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(
            "button.bigpdfview-segment-button { \
               min-width: 0; min-height: 0; padding: 3px 7px; }",
        );
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

pub(crate) fn action_button(icon_name: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon_name);
    set_button_icon_size(&button, ICON_PIXEL_SIZE);
    button.set_tooltip_text(Some(tooltip));
    button.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    button.set_has_frame(false);
    button.set_cursor_from_name(Some("pointer"));
    button
}

/// Aplica o cursor de mão em todos os botões da subárvore GTK.
pub(crate) fn apply_pointer_cursors(root: &gtk::Widget) {
    if root.is::<gtk::Button>()
        || root.is::<gtk::MenuButton>()
        || root.is::<gtk::CheckButton>()
    {
        root.set_cursor_from_name(Some("pointer"));
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        apply_pointer_cursors(&current);
        child = current.next_sibling();
    }
}

/// Faixa da cor atual do marca-texto embaixo do pincel: cor
/// sólida desenhada, visível em tema claro e escuro, também
/// para a cor personalizada.
pub(crate) fn highlight_swatch(color: crate::text_highlight::HighlightColor) -> gtk::DrawingArea {
    let swatch = gtk::DrawingArea::new();
    swatch.set_content_width(18);
    swatch.set_content_height(6);
    swatch.set_halign(gtk::Align::Center);
    swatch.set_valign(gtk::Align::Center);
    set_highlight_swatch(&swatch, color);
    swatch
}

pub(crate) fn set_highlight_swatch(
    swatch: &gtk::DrawingArea,
    color: crate::text_highlight::HighlightColor,
) {
    swatch.set_draw_func(move |_, context, width, height| {
        let (r, g, b, _) = color.rgba();
        context.set_source_rgba(r as f64, g as f64, b as f64, 1.0);
        let radius = height as f64 / 2.0;
        context.arc(
            radius,
            radius,
            radius,
            std::f64::consts::FRAC_PI_2,
            3.0 * std::f64::consts::FRAC_PI_2,
        );
        context.arc(
            width as f64 - radius,
            radius,
            radius,
            3.0 * std::f64::consts::FRAC_PI_2,
            std::f64::consts::FRAC_PI_2,
        );
        context.close_path();
        let _ = context.fill();
    });
    swatch.queue_draw();
}
