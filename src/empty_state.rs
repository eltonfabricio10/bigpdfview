//! Estado vazio da janela: o que o usuário vê sem nenhum documento
//! aberto. Convite claro, botão Abrir e os documentos recentes num
//! espaço centralizado (card de largura sensata) com rolagem
//! própria: até 50 por padrão, quantidade configurável nas
//! Preferências. Nome + caminho em cada linha, para homônimos de
//! pastas diferentes não se confundirem.
//!
//! Layout enxuto, a pedido registrado: ícone e textos um tanto
//! menores que o padrão grande da StatusPage, e a área de recentes
//! acompanha o conteúdo numa proporção suave: com poucos itens o
//! quadro encolhe até eles (sem vazio enorme); com muitos, para em
//! 45% da altura útil (percentual, para a proporção ser a mesma em
//! resolução maior ou menor) e rola por dentro — nunca toma a
//! tela. O título dos recentes fica colado no quadro, à
//! esquerda, com o botão discreto de limpar a lista à direita
//! (só aparece havendo recentes guardados), e o bloco desce um
//! tanto: o respiro
//! entre o botão Abrir e os recentes é proporcional à altura
//! (com piso e teto), para o conjunto ficar equilibrado em
//! janela baixa e alta, sem colar no fundo nem estourar.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::i18n::{tr, trf};
use crate::session::{current_app_settings, load_recent_documents, normalize_recent_limit};

/// Teto proporcional do quadro: 45% da altura útil da tela vazia.
/// Percentual, não px fixo — em outro PC com resolução maior a
/// proporção continua a mesma, sem o quadro virar um bloco enorme;
/// em janela baixa, encolhe junto sem espremer o resto.
const RECENTS_MAX_HEIGHT_PERCENT: i32 = 45;
/// Trava absoluta em linhas, só para janela altíssima: mesmo com
/// 45% de uma tela gigante, o quadro não passa de ~9 linhas
/// (nome + caminho); o resto rola dentro dele.
const RECENTS_MAX_VISIBLE_ROWS: i32 = 9;
/// Piso do quadro: ao menos uma linha visível em janela baixa,
/// em vez de a lista sumir.
const RECENTS_MIN_HEIGHT: i32 = 48;
/// Espaçamento entre linhas e respiro vertical da lista, os
/// mesmos valores usados na montagem abaixo.
const RECENTS_ROW_SPACING: i32 = 4;
const RECENTS_VERTICAL_MARGINS: i32 = 12;
/// Respiro extra acima do bloco de recentes (além do
/// espaçamento normal da coluna): 6% da altura útil, preso entre
/// piso e teto. Em janela alta o bloco desce mais; em janela
/// baixa, o piso mantém um respiro sem espremer a lista; o teto
/// impede o bloco de descolar do botão em tela gigante.
const RECENTS_TOP_GAP_PERCENT: i32 = 6;
const RECENTS_TOP_GAP_MIN: i32 = 20;
const RECENTS_TOP_GAP_MAX: i32 = 64;

/// Respiro acima dos recentes para a altura útil atual. Sem
/// altura medida ainda (abertura), vale o piso; o tick corrige
/// assim que a janela é medida.
fn recents_top_gap(root_height: i32) -> i32 {
    if root_height <= 0 {
        return RECENTS_TOP_GAP_MIN;
    }
    (root_height * RECENTS_TOP_GAP_PERCENT / 100).clamp(RECENTS_TOP_GAP_MIN, RECENTS_TOP_GAP_MAX)
}

/// Teto suave do quadro de recentes: 45% da altura útil, preso
/// entre o piso de uma linha e a trava de ~9 linhas. Sem altura
/// medida ainda (abertura), vale a trava; o tick corrige assim
/// que a janela é medida.
fn recents_max_height(root_height: i32, rows_cap: i32) -> i32 {
    if root_height <= 0 {
        return rows_cap.max(RECENTS_MIN_HEIGHT);
    }
    (root_height * RECENTS_MAX_HEIGHT_PERCENT / 100)
        .clamp(RECENTS_MIN_HEIGHT, rows_cap.max(RECENTS_MIN_HEIGHT))
}

/// Altura da trava de linhas a partir da altura real de uma linha
/// (fonte e tema mandam, não um chute fixo).
fn recents_rows_cap(row_height: i32) -> i32 {
    let rows = RECENTS_MAX_VISIBLE_ROWS;
    rows * row_height.max(1) + (rows - 1) * RECENTS_ROW_SPACING + RECENTS_VERTICAL_MARGINS
}

pub(crate) struct EmptyState {
    pub root: gtk::Box,
    recents_box: gtk::Box,
    recents_label: gtk::Label,
    clear_recents_button: gtk::Button,
    recents_scroll: gtk::ScrolledWindow,
    /// Trava de ~9 linhas, recalculada a cada lista nova; o teto
    /// final é 45% da altura útil (ver tick).
    recents_rows_cap: Rc<Cell<i32>>,
    on_recent: Rc<dyn Fn(PathBuf)>,
}

impl EmptyState {
    pub fn new(
        on_open: Rc<dyn Fn()>,
        on_open_folder: Rc<dyn Fn()>,
        on_recent: Rc<dyn Fn(PathBuf)>,
        on_clear_recents: Rc<dyn Fn()>,
    ) -> Self {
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
        open_button.connect_clicked(move |_| on_open());
        // Abrir a pasta inteira, ao lado: todos os PDF dela,
        // cada um numa aba (com subpastas, se marcar).
        let open_folder_button = gtk::Button::with_label(&tr("Open folder…"));
        open_folder_button.add_css_class("pill");
        open_folder_button.connect_clicked(move |_| on_open_folder());
        let open_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        open_row.set_halign(gtk::Align::Center);
        open_row.append(&open_button);
        open_row.append(&open_folder_button);

        // Título à esquerda sobre o quadro, colado nele, e o
        // limpar discreto à direita na mesma linha. O botão só
        // aparece havendo lista guardada (refresh decide).
        let recents_label = gtk::Label::new(Some(&tr("Recent")));
        recents_label.set_xalign(0.0);
        recents_label.set_halign(gtk::Align::Start);
        recents_label.set_hexpand(true);
        recents_label.add_css_class("heading");
        let clear_recents_button = gtk::Button::with_label(&tr("Clear recent"));
        clear_recents_button.add_css_class("flat");
        clear_recents_button.set_halign(gtk::Align::End);
        clear_recents_button.set_valign(gtk::Align::Center);
        clear_recents_button.set_tooltip_text(Some(&tr("Clear recent")));
        clear_recents_button.connect_clicked(move |_| on_clear_recents());
        let recents_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        recents_header.append(&recents_label);
        recents_header.append(&clear_recents_button);

        let recents_box = gtk::Box::new(gtk::Orientation::Vertical, RECENTS_ROW_SPACING);
        recents_box.set_hexpand(true);
        recents_box.set_margin_top(6);
        recents_box.set_margin_bottom(6);
        recents_box.set_margin_start(6);
        recents_box.set_margin_end(6);

        // Card com rolagem própria na altura do conteúdo: sem
        // vexpand e propagando a altura natural da lista, o quadro
        // encolhe até os itens quando são poucos (1 recente não
        // vira um quadro gigante vazio). Com muitos, o teto suave
        // (recents_max_height) para o crescimento e o resto rola
        // aqui dentro, sem empurrar ícone, título nem botão.
        let recents_scroll = gtk::ScrolledWindow::new();
        recents_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        recents_scroll.set_propagate_natural_height(true);
        recents_scroll.set_min_content_height(RECENTS_MIN_HEIGHT);
        recents_scroll.set_child(Some(&recents_box));
        let recents_card = gtk::Frame::new(None);
        recents_card.add_css_class("card");
        recents_card.set_child(Some(&recents_scroll));

        // Título colado no quadro: respiro pequeno entre os dois.
        // Antes do bloco, respiro maior e proporcional à altura
        // (recents_top_gap, aplicado no tick): o bloco desce sem
        // colar no fundo.
        let recents = gtk::Box::new(gtk::Orientation::Vertical, 6);
        recents.set_margin_top(RECENTS_TOP_GAP_MIN);
        recents.append(&recents_header);
        recents.append(&recents_card);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.set_hexpand(true);
        content.set_vexpand(true);
        content.append(&icon);
        content.append(&title);
        content.append(&description);
        content.append(&open_row);
        content.append(&recents);

        // Largura sensata e centralizada: em janela larga o card não
        // espalha; em janela estreita ele encolhe sem cortar.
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

        // Teto e respiro acompanhando a janela: 45% da altura útil
        // com a trava de linhas, e o bloco descendo na proporção
        // da altura. O tick só mexe quando o valor muda
        // (redimensionar), sem custo por quadro.
        let recents_rows_cap = Rc::new(Cell::new(recents_rows_cap(56)));
        let scroll_for_tick = recents_scroll.clone();
        let cap_for_tick = recents_rows_cap.clone();
        let recents_for_tick = recents.clone();
        root.add_tick_callback(move |root, _clock| {
            let cap = recents_max_height(root.height(), cap_for_tick.get());
            if scroll_for_tick.max_content_height() != cap {
                scroll_for_tick.set_max_content_height(cap);
            }
            let gap = recents_top_gap(root.height());
            if recents_for_tick.margin_top() != gap {
                recents_for_tick.set_margin_top(gap);
            }
            gtk::glib::ControlFlow::Continue
        });

        let empty_state = Self {
            root,
            recents_box,
            recents_label,
            clear_recents_button,
            recents_scroll,
            recents_rows_cap,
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
        let stored = load_recent_documents();
        // Limpar vale para a lista guardada inteira, inclusive
        // entrada de arquivo que já sumiu: havendo qualquer uma,
        // o botão aparece; lista vazia, ele some junto.
        self.clear_recents_button.set_visible(!stored.is_empty());
        let recents: Vec<PathBuf> = stored
            .into_iter()
            .filter(|path| path.is_file())
            .take(limit)
            .collect();
        if recents.is_empty() {
            self.recents_label.set_text(&tr("Recent"));
            let label = gtk::Label::new(Some(&tr(
                "No recent documents yet. Open a PDF and it will appear here.",
            )));
            label.set_xalign(0.0);
            label.set_wrap(true);
            label.add_css_class("dim-label");
            self.recents_box.append(&label);
            self.update_recents_cap();
            return;
        }
        self.recents_label.set_text(&trf(
            "Recent ({count})",
            &[("count", recents.len().to_string())],
        ));
        for path in recents {
            self.recents_box.append(&self.recent_button(path));
        }
        self.update_recents_cap();
    }

    /// Recalcula a trava de linhas pela altura real da primeira
    /// linha e já aplica o teto proporcional à altura atual.
    fn update_recents_cap(&self) {
        // Piso sem sobra: com conteúdo menor que o piso (mensagem
        // de nenhum recente), o quadro encolhe até ele também.
        let (_, box_natural, _, _) = self.recents_box.measure(gtk::Orientation::Vertical, -1);
        if box_natural > 0 {
            self.recents_scroll
                .set_min_content_height(box_natural.min(RECENTS_MIN_HEIGHT));
        }
        if let Some(first) = self.recents_box.first_child() {
            let (_, natural, _, _) = first.measure(gtk::Orientation::Vertical, -1);
            if natural > 0 {
                self.recents_rows_cap.set(recents_rows_cap(natural));
            }
        }
        let cap = recents_max_height(self.root.height(), self.recents_rows_cap.get());
        self.recents_scroll.set_max_content_height(cap);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recents_cap_is_proportional_to_window_height() {
        let rows_cap = recents_rows_cap(56);
        // Janela baixa e janela alta (outro PC, resolução maior):
        // o teto acompanha a altura na mesma proporção de 45%.
        assert_eq!(recents_max_height(620, rows_cap), 279);
        assert_eq!(recents_max_height(1120, rows_cap), 504);
        // Janela altíssima: a trava de ~9 linhas impede o quadro
        // de virar um bloco enorme mesmo com 45% de tela gigante.
        assert_eq!(recents_max_height(2000, rows_cap), rows_cap);
        // Janela bem baixa: piso de uma linha, lista não some.
        assert_eq!(recents_max_height(80, rows_cap), RECENTS_MIN_HEIGHT);
        // Sem altura medida ainda: vale a trava, tick corrige.
        assert_eq!(recents_max_height(0, rows_cap), rows_cap);
    }

    #[test]
    fn recents_top_gap_is_proportional_with_floor_and_ceiling() {
        // Janela baixa: piso, respiro sem espremer a lista.
        assert_eq!(recents_top_gap(300), RECENTS_TOP_GAP_MIN);
        // Janela comum e alta: desce na proporção de 6%.
        assert_eq!(recents_top_gap(700), 42);
        assert_eq!(recents_top_gap(1000), 60);
        // Tela gigante: teto, bloco não descola do botão.
        assert_eq!(recents_top_gap(2000), RECENTS_TOP_GAP_MAX);
        // Sem altura medida ainda: piso, tick corrige.
        assert_eq!(recents_top_gap(0), RECENTS_TOP_GAP_MIN);
    }

    #[test]
    fn recents_rows_cap_counts_spacing_and_margins() {
        // 9 linhas de 56 + 8 respiros de 4 + 12 de margem vertical.
        assert_eq!(recents_rows_cap(56), 9 * 56 + 8 * 4 + 12);
    }
}
