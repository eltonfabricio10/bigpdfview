use gtk4 as gtk;

use crate::session::{default_shortcuts, AppSettings};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyAction {
    NextPage,
    PreviousPage,
    FirstPage,
    LastPage,
    ZoomIn,
    ZoomOut,
    FitWidth,
    FitPage,
    RotateLeft,
    RotateRight,
    ToggleMirror,
    OpenFile,
    /// Abrir uma pasta inteira (Ctrl+Shift+O).
    OpenFolder,
    FocusSearch,
    Print,
    CopySelection,
    CopyPageImage,
    SetBookmark,
    GoToBookmark,
    /// Marcar/desmarcar o texto selecionado na tela (Ctrl+H).
    MarkText,
    /// Desfazer a última ação de marca (Ctrl+Z, fixo).
    UndoMark,
    SelectAll,
    CloseTab,
    NextTab,
    PreviousTab,
    /// Lista de abas (Ctrl+Shift+L): abrir o popover da faixa
    /// para trocar de documento pelo nome.
    TabList,
    NextMatch,
    PreviousMatch,
    ZoomActual,
    /// Setas ↑/↓/←/→: rolar a tela principal (não são
    /// configuráveis; remapear próxima/anterior página não as
    /// mata, nem elas matam os aliases de página). Seta lateral
    /// rola de lado quando há conteúdo fora da vista e nunca
    /// vira página: virar página fica em PageDown/PageUp,
    /// Espaço e j/k (ou na tecla que a pessoa configurar).
    ScrollDown,
    ScrollUp,
    ScrollRight,
    ScrollLeft,
}

/// Com o foco num campo de texto (busca, página digitada, senha),
/// a tecla é do campo: Home/End movem o cursor, letras digitam.
/// Só comandos de janela/aba/busca atravessam. Função pura para o
/// teste travar que primeira/última página não roubam o campo.
pub(crate) fn passes_while_editing(action: KeyAction) -> bool {
    matches!(
        action,
        KeyAction::OpenFile
            | KeyAction::OpenFolder
            | KeyAction::Print
            | KeyAction::FocusSearch
            | KeyAction::CloseTab
            | KeyAction::NextTab
            | KeyAction::PreviousTab
            | KeyAction::TabList
            | KeyAction::NextMatch
            | KeyAction::PreviousMatch
    )
}

fn normalize_shortcut_fragment(value: &str) -> String {
    value
        .trim()
        .replace(['_', '-'], "")
        .replace(' ', "")
        .to_ascii_lowercase()
}

/// Some keysyms are only produced with Shift held — "plus" is Shift+"=" on
/// most layouts. That Shift is part of the key itself, not a shortcut
/// modifier, so it must not disqualify the shortcut.
/// Nomes que a pessoa digita nas Configurações × keysym que o GTK
/// entrega: "Enter" chega como "Return". Sem canonizar, o atalho
/// gravado nunca disparava.
fn canonical_key_name(key: &str) -> String {
    match key {
        "enter" => "return".to_string(),
        "esc" => "escape".to_string(),
        other => other.to_string(),
    }
}

fn shift_is_inherent_to_key(key: &str) -> bool {
    matches!(key, "plus")
}

fn shortcut_matches(value: &str, key: &str, modifiers: u32) -> bool {
    let fragments = value
        .split('+')
        .map(str::trim)
        .filter(|fragment| !fragment.is_empty())
        .collect::<Vec<_>>();
    if fragments.is_empty() {
        return false;
    }

    let expected_key = if let Some(last) = fragments.last() {
        canonical_key_name(&normalize_shortcut_fragment(last))
    } else {
        String::new()
    };
    let key_name = canonical_key_name(&normalize_shortcut_fragment(key));
    if expected_key != key_name {
        return false;
    }

    let modifier_mask = gtk::gdk::ModifierType::CONTROL_MASK.bits()
        | gtk::gdk::ModifierType::ALT_MASK.bits()
        | gtk::gdk::ModifierType::SHIFT_MASK.bits()
        | gtk::gdk::ModifierType::META_MASK.bits()
        | gtk::gdk::ModifierType::SUPER_MASK.bits()
        | gtk::gdk::ModifierType::HYPER_MASK.bits();
    let mut expected_modifiers = 0;
    for fragment in &fragments[..fragments.len() - 1] {
        let modifier = match normalize_shortcut_fragment(fragment).as_str() {
            "ctrl" | "control" => gtk::gdk::ModifierType::CONTROL_MASK.bits(),
            "alt" => gtk::gdk::ModifierType::ALT_MASK.bits(),
            "shift" => gtk::gdk::ModifierType::SHIFT_MASK.bits(),
            "meta" | "cmd" => gtk::gdk::ModifierType::META_MASK.bits(),
            "super" => gtk::gdk::ModifierType::SUPER_MASK.bits(),
            "hyper" => gtk::gdk::ModifierType::HYPER_MASK.bits(),
            _ => return false,
        };
        if expected_modifiers & modifier != 0 {
            return false;
        }
        expected_modifiers |= modifier;
    }

    let mut actual_modifiers = modifiers & modifier_mask;
    if shift_is_inherent_to_key(&key_name) {
        // "Shift+Plus" gravado também casa: o Shift já faz parte
        // da tecla, dos dois lados da comparação.
        actual_modifiers &= !gtk::gdk::ModifierType::SHIFT_MASK.bits();
        expected_modifiers &= !gtk::gdk::ModifierType::SHIFT_MASK.bits();
    }
    expected_modifiers == actual_modifiers
}

pub(crate) fn resolve_key_action(key: &str, modifiers: u32) -> Option<KeyAction> {
    let normalized = key.trim();
    let lowered = normalized.to_ascii_lowercase().replace(['_', '-'], "");
    let ctrl = gtk::gdk::ModifierType::CONTROL_MASK.bits();
    let modifier_mask = ctrl
        | gtk::gdk::ModifierType::ALT_MASK.bits()
        | gtk::gdk::ModifierType::SHIFT_MASK.bits()
        | gtk::gdk::ModifierType::META_MASK.bits()
        | gtk::gdk::ModifierType::SUPER_MASK.bits()
        | gtk::gdk::ModifierType::HYPER_MASK.bits();
    let has_only_ctrl = modifiers & modifier_mask == ctrl;
    let has_no_modifiers = modifiers & modifier_mask == 0;
    // A bare Shift is not a modifier for keys that need it to exist (see
    // `shift_is_inherent_to_key`): "plus" arrives with Shift held.
    let has_only_inherent_shift = modifiers & modifier_mask
        == gtk::gdk::ModifierType::SHIFT_MASK.bits()
        && shift_is_inherent_to_key(&lowered);
    let has_plain_modifiers = has_no_modifiers || has_only_inherent_shift;
    let ctrl_shift = ctrl | gtk::gdk::ModifierType::SHIFT_MASK.bits();

    if has_only_ctrl && lowered == "o" {
        return Some(KeyAction::OpenFile);
    }
    if modifiers & modifier_mask == ctrl_shift && lowered == "o" {
        return Some(KeyAction::OpenFolder);
    }
    if has_only_ctrl && lowered == "f" {
        return Some(KeyAction::FocusSearch);
    }
    if has_only_ctrl && lowered == "p" {
        return Some(KeyAction::Print);
    }
    if modifiers & modifier_mask == ctrl_shift && lowered == "c" {
        return Some(KeyAction::CopyPageImage);
    }
    if has_only_ctrl && lowered == "c" {
        return Some(KeyAction::CopySelection);
    }
    if has_only_ctrl && lowered == "a" {
        return Some(KeyAction::SelectAll);
    }
    if has_only_ctrl && lowered == "z" {
        return Some(KeyAction::UndoMark);
    }
    if has_only_ctrl && lowered == "w" {
        return Some(KeyAction::CloseTab);
    }
    if (has_only_ctrl && (lowered == "tab" || lowered == "pagedown"))
        || (modifiers & modifier_mask == ctrl && lowered == "pagedown")
    {
        return Some(KeyAction::NextTab);
    }
    if (modifiers & modifier_mask == ctrl_shift && lowered == "tab")
        || (has_only_ctrl && lowered == "pageup")
    {
        return Some(KeyAction::PreviousTab);
    }
    if modifiers & modifier_mask == ctrl_shift && lowered == "l" {
        return Some(KeyAction::TabList);
    }
    if has_only_ctrl && (lowered == "plus" || lowered == "equal" || lowered == "kpadd") {
        return Some(KeyAction::ZoomIn);
    }
    if has_only_ctrl && (lowered == "minus" || lowered == "kpsubtract") {
        return Some(KeyAction::ZoomOut);
    }
    if has_only_ctrl && lowered == "0" {
        return Some(KeyAction::ZoomActual);
    }
    if lowered == "b" && modifiers & modifier_mask == gtk::gdk::ModifierType::SHIFT_MASK.bits() {
        return Some(KeyAction::GoToBookmark);
    }
    if lowered == "f3" && has_no_modifiers {
        return Some(KeyAction::NextMatch);
    }
    if lowered == "f3" && modifiers & modifier_mask == gtk::gdk::ModifierType::SHIFT_MASK.bits() {
        return Some(KeyAction::PreviousMatch);
    }

    if has_plain_modifiers {
        match lowered.as_str() {
            "pagedown" | "space" | "j" => Some(KeyAction::NextPage),
            "pageup" | "k" => Some(KeyAction::PreviousPage),
            "down" | "kpdown" => Some(KeyAction::ScrollDown),
            "up" | "kpup" => Some(KeyAction::ScrollUp),
            "right" | "kpright" => Some(KeyAction::ScrollRight),
            "left" | "kpleft" => Some(KeyAction::ScrollLeft),
            "home" | "kphome" => Some(KeyAction::FirstPage),
            "end" | "kpend" => Some(KeyAction::LastPage),
            "plus" | "equal" | "kpadd" => Some(KeyAction::ZoomIn),
            "minus" | "kpsubtract" => Some(KeyAction::ZoomOut),
            "f" => Some(KeyAction::FitWidth),
            "g" => Some(KeyAction::FitPage),
            "l" => Some(KeyAction::RotateLeft),
            "r" => Some(KeyAction::RotateRight),
            "m" => Some(KeyAction::ToggleMirror),
            "b" => Some(KeyAction::SetBookmark),
            _ => None,
        }
    } else {
        None
    }
}

fn action_setting_key(action: KeyAction) -> &'static str {
    match action {
        KeyAction::OpenFile => "open_file",
        KeyAction::OpenFolder => "open_folder",
        KeyAction::FocusSearch => "focus_search",
        KeyAction::Print => "print",
        KeyAction::NextPage => "next_page",
        KeyAction::PreviousPage => "previous_page",
        KeyAction::ZoomIn => "zoom_in",
        KeyAction::ZoomOut => "zoom_out",
        KeyAction::FitWidth => "fit_width",
        KeyAction::FitPage => "fit_page",
        KeyAction::RotateLeft => "rotate_left",
        KeyAction::RotateRight => "rotate_right",
        KeyAction::ToggleMirror => "mirror_page",
        // B54: Home/End were missing from the settings map, so a
        // custom shortcut could never override them — and the
        // "first_page"/"last_page" rows in the settings dialog wrote
        // keys nothing read.
        KeyAction::FirstPage => "first_page",
        KeyAction::LastPage => "last_page",
        // Copiar/selecionar tudo são atalhos fixos do sistema,
        // fora das configurações de atalhos.
        KeyAction::CopySelection => "copy_selection",
        KeyAction::CopyPageImage => "copy_page_image",
        KeyAction::SetBookmark => "set_bookmark",
        KeyAction::GoToBookmark => "go_to_bookmark",
        KeyAction::MarkText => "mark_text",
        // Ctrl+Z fixo, como copiar/selecionar tudo.
        KeyAction::UndoMark => "undo_mark",
        KeyAction::SelectAll => "select_all",
        KeyAction::CloseTab => "close_tab",
        KeyAction::NextTab => "next_tab",
        KeyAction::PreviousTab => "previous_tab",
        KeyAction::TabList => "tab_list",
        KeyAction::NextMatch => "next_match",
        KeyAction::PreviousMatch => "previous_match",
        KeyAction::ZoomActual => "zoom_actual",
        // Sem linha nas Configurações nem padrão em
        // default_shortcuts: a chave só existe para o mapa ser
        // exaustivo, e a ausência de padrão é o que impede um
        // remapeamento de página de matar as setas de rolagem.
        KeyAction::ScrollDown => "scroll_down",
        KeyAction::ScrollUp => "scroll_up",
        KeyAction::ScrollRight => "scroll_right",
        KeyAction::ScrollLeft => "scroll_left",
    }
}

pub(crate) fn resolve_key_action_with_settings(
    key: &str,
    modifiers: u32,
    settings: &AppSettings,
) -> Option<KeyAction> {
    let custom_map = [
        ("open_file", KeyAction::OpenFile),
        ("open_folder", KeyAction::OpenFolder),
        ("focus_search", KeyAction::FocusSearch),
        ("print", KeyAction::Print),
        ("next_page", KeyAction::NextPage),
        ("previous_page", KeyAction::PreviousPage),
        ("zoom_in", KeyAction::ZoomIn),
        ("zoom_out", KeyAction::ZoomOut),
        ("fit_width", KeyAction::FitWidth),
        ("fit_page", KeyAction::FitPage),
        ("rotate_left", KeyAction::RotateLeft),
        ("rotate_right", KeyAction::RotateRight),
        ("mirror_page", KeyAction::ToggleMirror),
        ("first_page", KeyAction::FirstPage),
        ("last_page", KeyAction::LastPage),
        ("tab_list", KeyAction::TabList),
        ("copy_page_image", KeyAction::CopyPageImage),
        ("set_bookmark", KeyAction::SetBookmark),
        ("go_to_bookmark", KeyAction::GoToBookmark),
        ("mark_text", KeyAction::MarkText),
    ];

    // Ctrl+C/Ctrl+A são fixos do sistema: uma configuração antiga
    // que remapeou outra ação para eles não pode roubar copiar/
    // selecionar (a validação das Configurações recusa gravar).
    if let Some(action @ (KeyAction::CopySelection | KeyAction::SelectAll | KeyAction::UndoMark)) =
        resolve_key_action(key, modifiers)
    {
        return Some(action);
    }

    for (action_name, action) in custom_map {
        if settings
            .shortcuts
            .get(action_name)
            .is_some_and(|value| shortcut_matches(value, key, modifiers))
        {
            return Some(action);
        }
    }

    let default_action = resolve_key_action(key, modifiers)?;
    let action_name = action_setting_key(default_action);
    let defaults = default_shortcuts();
    if let (Some(default), Some(configured)) = (
        defaults.get(action_name),
        settings.shortcuts.get(action_name),
    ) {
        // Remapeou a ação: TODOS os aliases padrão dela morrem
        // (Espaço/j, =/KP_Add…), não só a tecla padrão exata —
        // senão o remapeamento era fingimento.
        let remapped = !shortcut_matches(configured, key, modifiers)
            && crate::dialogs::normalized_shortcut(configured)
                != crate::dialogs::normalized_shortcut(default);
        if remapped {
            return None;
        }
    }
    Some(default_action)
}

#[cfg(test)]
mod tests {
    use super::{
        passes_while_editing, resolve_key_action, resolve_key_action_with_settings,
        shortcut_matches, KeyAction,
    };
    use gtk4 as gtk;

    const SHIFT: u32 = gtk::gdk::ModifierType::SHIFT_MASK.bits();
    const CTRL: u32 = gtk::gdk::ModifierType::CONTROL_MASK.bits();

    #[test]
    fn plus_zooms_in_even_with_the_shift_it_needs() {
        // On most layouts "+" is Shift+"=": the Shift is part of the key.
        assert_eq!(resolve_key_action("plus", SHIFT), Some(KeyAction::ZoomIn));
        assert_eq!(resolve_key_action("plus", 0), Some(KeyAction::ZoomIn));
        assert_eq!(resolve_key_action("equal", 0), Some(KeyAction::ZoomIn));
        assert_eq!(resolve_key_action("KP_Add", 0), Some(KeyAction::ZoomIn));
    }

    #[test]
    fn plus_shortcut_matches_with_or_without_shift() {
        assert!(shortcut_matches("Plus", "plus", SHIFT));
        assert!(shortcut_matches("Plus", "plus", 0));
        assert!(!shortcut_matches("Plus", "minus", 0));
    }

    #[test]
    fn ctrl_p_prints_and_plain_p_does_not() {
        assert_eq!(resolve_key_action("p", CTRL), Some(KeyAction::Print));
        assert_eq!(resolve_key_action("P", CTRL), Some(KeyAction::Print));
        assert_eq!(resolve_key_action("p", 0), None);
        assert_eq!(resolve_key_action("p", CTRL | SHIFT), None);
    }

    #[test]
    fn ctrl_c_copies_and_ctrl_a_selects_all() {
        assert_eq!(
            resolve_key_action("c", CTRL),
            Some(KeyAction::CopySelection)
        );
        assert_eq!(resolve_key_action("a", CTRL), Some(KeyAction::SelectAll));
        assert_eq!(
            resolve_key_action("c", CTRL | SHIFT),
            Some(KeyAction::CopyPageImage)
        );
        assert_eq!(resolve_key_action("c", 0), None);
        assert_eq!(resolve_key_action("a", CTRL | SHIFT), None);
        assert_eq!(resolve_key_action("b", 0), Some(KeyAction::SetBookmark));
        assert_eq!(
            resolve_key_action("B", SHIFT),
            Some(KeyAction::GoToBookmark)
        );
        assert_eq!(resolve_key_action("b", CTRL), None);
    }

    #[test]
    fn tab_match_and_zoom_shortcuts_exist() {
        assert_eq!(resolve_key_action("w", CTRL), Some(KeyAction::CloseTab));
        assert_eq!(resolve_key_action("Tab", CTRL), Some(KeyAction::NextTab));
        assert_eq!(
            resolve_key_action("Tab", CTRL | SHIFT),
            Some(KeyAction::PreviousTab)
        );
        assert_eq!(
            resolve_key_action("PageDown", CTRL),
            Some(KeyAction::NextTab)
        );
        assert_eq!(
            resolve_key_action("PageUp", CTRL),
            Some(KeyAction::PreviousTab)
        );
        assert_eq!(resolve_key_action("F3", 0), Some(KeyAction::NextMatch));
        assert_eq!(
            resolve_key_action("F3", SHIFT),
            Some(KeyAction::PreviousMatch)
        );
        assert_eq!(resolve_key_action("0", CTRL), Some(KeyAction::ZoomActual));
        assert_eq!(resolve_key_action("plus", CTRL), Some(KeyAction::ZoomIn));
        assert_eq!(resolve_key_action("minus", CTRL), Some(KeyAction::ZoomOut));
        // Lista de abas: Ctrl+Shift+L, sem roubar o L de girar.
        assert_eq!(
            resolve_key_action("L", CTRL | SHIFT),
            Some(KeyAction::TabList)
        );
        assert_eq!(resolve_key_action("l", 0), Some(KeyAction::RotateLeft));
        assert_eq!(resolve_key_action("l", CTRL), None);
        assert_eq!(resolve_key_action("m", 0), Some(KeyAction::ToggleMirror));
        assert_eq!(resolve_key_action("m", CTRL), None);
        assert!(!passes_while_editing(KeyAction::ToggleMirror));
    }

    #[test]
    fn typed_enter_and_shift_plus_are_not_dead_shortcuts() {
        // "Enter" digitado casa com o keysym Return; "Shift+Plus"
        // casa com o plus que já nasce com Shift.
        assert!(shortcut_matches("Enter", "Return", 0));
        assert!(shortcut_matches("Shift+Plus", "plus", SHIFT));
        assert_eq!(
            crate::dialogs::normalized_shortcut("Enter").as_deref(),
            Some("return")
        );
        assert_eq!(
            crate::dialogs::normalized_shortcut("Shift+Plus").as_deref(),
            Some("plus")
        );
        // Esc/Tab são reservados: a validação recusa gravar.
        assert_eq!(crate::dialogs::normalized_shortcut("Escape"), None);
        assert_eq!(crate::dialogs::normalized_shortcut("Ctrl+Tab"), None);
    }

    #[test]
    fn remapping_kills_all_default_aliases_and_ctrl_c_stays_fixed() {
        let mut settings = crate::session::AppSettings::default();
        settings
            .shortcuts
            .insert("next_page".to_string(), "N".to_string());
        settings
            .shortcuts
            .insert("print".to_string(), "Ctrl+C".to_string());
        // Aliases velhos morrem junto com a tecla padrão; a seta
        // lateral não é alias de página, é rolagem e fica.
        assert_eq!(
            resolve_key_action_with_settings("space", 0, &settings),
            None
        );
        assert_eq!(
            resolve_key_action_with_settings("Right", 0, &settings),
            Some(KeyAction::ScrollRight)
        );
        assert_eq!(resolve_key_action_with_settings("j", 0, &settings), None);
        assert_eq!(
            resolve_key_action_with_settings("n", 0, &settings),
            Some(KeyAction::NextPage)
        );
        // Quem configurar a seta como próxima página, por
        // escolha própria, continua virando página com ela.
        settings
            .shortcuts
            .insert("next_page".to_string(), "Right".to_string());
        assert_eq!(
            resolve_key_action_with_settings("Right", 0, &settings),
            Some(KeyAction::NextPage)
        );
        // Configuração antiga com Imprimir=Ctrl+C não rouba copiar.
        assert_eq!(
            resolve_key_action_with_settings("c", CTRL, &settings),
            Some(KeyAction::CopySelection)
        );
    }

    #[test]
    fn arrow_keys_scroll_and_require_no_modifiers() {
        assert_eq!(resolve_key_action("Down", 0), Some(KeyAction::ScrollDown));
        assert_eq!(resolve_key_action("Up", 0), Some(KeyAction::ScrollUp));
        assert_eq!(
            resolve_key_action("KP_Down", 0),
            Some(KeyAction::ScrollDown)
        );
        assert_eq!(resolve_key_action("KP_Up", 0), Some(KeyAction::ScrollUp));
        // Com modificador, seta não é rolagem (Ctrl+↓ continua livre
        // para o sistema/campo focado).
        assert_eq!(resolve_key_action("Down", CTRL), None);
        assert_eq!(resolve_key_action("Up", SHIFT), None);
        // ←/→ rolam de lado, nunca viram página; virar página
        // fica em PageDown/PageUp, Espaço e j/k.
        assert_eq!(resolve_key_action("Right", 0), Some(KeyAction::ScrollRight));
        assert_eq!(resolve_key_action("Left", 0), Some(KeyAction::ScrollLeft));
        assert_eq!(
            resolve_key_action("KP_Right", 0),
            Some(KeyAction::ScrollRight)
        );
        assert_eq!(
            resolve_key_action("KP_Left", 0),
            Some(KeyAction::ScrollLeft)
        );
        assert_eq!(resolve_key_action("Right", CTRL), None);
        assert_eq!(resolve_key_action("Left", SHIFT), None);
        assert_eq!(resolve_key_action("PageDown", 0), Some(KeyAction::NextPage));
        assert_eq!(
            resolve_key_action("PageUp", 0),
            Some(KeyAction::PreviousPage)
        );
        // Campo de texto: seta lateral é do cursor, não atravessa.
        assert!(!passes_while_editing(KeyAction::ScrollRight));
        assert!(!passes_while_editing(KeyAction::ScrollLeft));
    }

    #[test]
    fn remapping_page_keys_does_not_kill_scroll_arrows() {
        let mut settings = crate::session::AppSettings::default();
        settings
            .shortcuts
            .insert("next_page".to_string(), "N".to_string());
        settings
            .shortcuts
            .insert("previous_page".to_string(), "B".to_string());
        // Aliases de página morrem, setas de rolagem ficam.
        assert_eq!(
            resolve_key_action_with_settings("Right", 0, &settings),
            Some(KeyAction::ScrollRight)
        );
        assert_eq!(
            resolve_key_action_with_settings("Down", 0, &settings),
            Some(KeyAction::ScrollDown)
        );
        assert_eq!(
            resolve_key_action_with_settings("Up", 0, &settings),
            Some(KeyAction::ScrollUp)
        );
        assert_eq!(
            resolve_key_action_with_settings("n", 0, &settings),
            Some(KeyAction::NextPage)
        );
    }

    #[test]
    fn home_end_jump_to_first_last_and_stay_out_of_text_fields() {
        // Padrão: Home primeira, End última, sem modificador.
        assert_eq!(resolve_key_action("Home", 0), Some(KeyAction::FirstPage));
        assert_eq!(resolve_key_action("End", 0), Some(KeyAction::LastPage));
        assert_eq!(resolve_key_action("KP_Home", 0), Some(KeyAction::FirstPage));
        assert_eq!(resolve_key_action("KP_End", 0), Some(KeyAction::LastPage));
        assert_eq!(resolve_key_action("Home", CTRL), None);
        assert_eq!(resolve_key_action("End", SHIFT), None);
        // Configurável: remapear mata o Home/End padrão e a tecla
        // nova assume (mesmo caminho das Configurações).
        let mut settings = crate::session::AppSettings::default();
        settings
            .shortcuts
            .insert("first_page".to_string(), "Ctrl+Home".to_string());
        settings
            .shortcuts
            .insert("last_page".to_string(), "Ctrl+End".to_string());
        assert_eq!(resolve_key_action_with_settings("Home", 0, &settings), None);
        assert_eq!(resolve_key_action_with_settings("End", 0, &settings), None);
        assert_eq!(
            resolve_key_action_with_settings("Home", CTRL, &settings),
            Some(KeyAction::FirstPage)
        );
        assert_eq!(
            resolve_key_action_with_settings("End", CTRL, &settings),
            Some(KeyAction::LastPage)
        );
        // Dentro de campo de texto (busca/página), Home/End são do
        // cursor: a ação não atravessa a guarda de edição.
        assert!(!passes_while_editing(KeyAction::FirstPage));
        assert!(!passes_while_editing(KeyAction::LastPage));
        assert!(passes_while_editing(KeyAction::FocusSearch));
    }

    #[test]
    fn plain_keys_still_require_no_modifiers() {
        assert_eq!(resolve_key_action("pagedown", 0), Some(KeyAction::NextPage));
        assert_eq!(resolve_key_action("pagedown", SHIFT), None);
        assert_eq!(resolve_key_action("f", 0), Some(KeyAction::FitWidth));
        assert_eq!(resolve_key_action("f", SHIFT), None);
    }
}
