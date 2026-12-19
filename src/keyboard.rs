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
    OpenFile,
    FocusSearch,
    Print,
    CopySelection,
    SelectAll,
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
        normalize_shortcut_fragment(last)
    } else {
        String::new()
    };
    let key_name = normalize_shortcut_fragment(key);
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
        actual_modifiers &= !gtk::gdk::ModifierType::SHIFT_MASK.bits();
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

    if has_only_ctrl && lowered == "o" {
        return Some(KeyAction::OpenFile);
    }
    if has_only_ctrl && lowered == "f" {
        return Some(KeyAction::FocusSearch);
    }
    if has_only_ctrl && lowered == "p" {
        return Some(KeyAction::Print);
    }
    if has_only_ctrl && lowered == "c" {
        return Some(KeyAction::CopySelection);
    }
    if has_only_ctrl && lowered == "a" {
        return Some(KeyAction::SelectAll);
    }

    if has_plain_modifiers {
        match lowered.as_str() {
            "pagedown" | "space" | "right" | "j" => Some(KeyAction::NextPage),
            "pageup" | "left" | "k" => Some(KeyAction::PreviousPage),
            "home" => Some(KeyAction::FirstPage),
            "end" => Some(KeyAction::LastPage),
            "plus" | "equal" | "kpadd" => Some(KeyAction::ZoomIn),
            "minus" | "kpsubtract" => Some(KeyAction::ZoomOut),
            "f" => Some(KeyAction::FitWidth),
            "g" => Some(KeyAction::FitPage),
            "l" => Some(KeyAction::RotateLeft),
            "r" => Some(KeyAction::RotateRight),
            _ => None,
        }
    } else {
        None
    }
}

fn action_setting_key(action: KeyAction) -> &'static str {
    match action {
        KeyAction::OpenFile => "open_file",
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
        // B54: Home/End were missing from the settings map, so a
        // custom shortcut could never override them — and the
        // "first_page"/"last_page" rows in the settings dialog wrote
        // keys nothing read.
        KeyAction::FirstPage => "first_page",
        KeyAction::LastPage => "last_page",
        // Copiar/selecionar tudo são atalhos fixos do sistema,
        // fora das configurações de atalhos.
        KeyAction::CopySelection => "copy_selection",
        KeyAction::SelectAll => "select_all",
    }
}

pub(crate) fn resolve_key_action_with_settings(
    key: &str,
    modifiers: u32,
    settings: &AppSettings,
) -> Option<KeyAction> {
    let custom_map = [
        ("open_file", KeyAction::OpenFile),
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
        ("first_page", KeyAction::FirstPage),
        ("last_page", KeyAction::LastPage),
    ];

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
        if shortcut_matches(default, key, modifiers)
            && !shortcut_matches(configured, key, modifiers)
        {
            return None;
        }
    }
    Some(default_action)
}

#[cfg(test)]
mod tests {
    use super::{resolve_key_action, shortcut_matches, KeyAction};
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
        assert_eq!(resolve_key_action("c", 0), None);
        assert_eq!(resolve_key_action("a", CTRL | SHIFT), None);
    }

    #[test]
    fn plain_keys_still_require_no_modifiers() {
        assert_eq!(resolve_key_action("pagedown", 0), Some(KeyAction::NextPage));
        assert_eq!(resolve_key_action("pagedown", SHIFT), None);
        assert_eq!(resolve_key_action("f", 0), Some(KeyAction::FitWidth));
        assert_eq!(resolve_key_action("f", SHIFT), None);
    }
}
