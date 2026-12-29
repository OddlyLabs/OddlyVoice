//! Native key codes are data. Keep labels, candidate actions and modifier masks together.
use crate::{ALT, CTRL, META, SHIFT, Special};
#[derive(Clone, Copy, Debug)]
pub struct HoldKey {
    pub id: &'static str,
    pub code: u32,
    pub name: &'static str,
}
impl HoldKey {
    const fn new(id: &'static str, code: u32, name: &'static str) -> Self {
        Self { id, code, name }
    }
}

#[cfg(windows)]
mod layout {
    use super::*;
    pub const HOLD: [HoldKey; 3] = [
        HoldKey::new("rightAlt", 0xa5, "右 Alt"),
        HoldKey::new("rightCtrl", 0xa3, "右 Ctrl"),
        HoldKey::new("rightShift", 0xa1, "右 Shift"),
    ];
    pub const MASKS: &[(u32, u8, &str)] = &[
        (0xa2, CTRL, "左 Ctrl"),
        (HOLD[1].code, CTRL, HOLD[1].name),
        (0xa4, ALT, "左 Alt"),
        (HOLD[0].code, ALT, HOLD[0].name),
        (0xa0, SHIFT, "左 Shift"),
        (HOLD[2].code, SHIFT, HOLD[2].name),
        (0x5b, META, "左 Win"),
        (0x5c, META, "右 Win"),
    ];
    pub const ACTIONS: &[(u32, Special, &str)] = &[
        (9, Special::Tab, "Tab"),
        (13, Special::Enter, "Enter"),
        (27, Special::Escape, "Esc"),
        (38, Special::Up, "↑"),
        (40, Special::Down, "↓"),
    ];
    pub const DIGITS: [u32; 9] = [49, 50, 51, 52, 53, 54, 55, 56, 57];
    pub const EXTRAS: &[(u32, &str)] = &[
        (8, "Backspace"),
        (32, "Space"),
        (33, "PgUp"),
        (34, "PgDn"),
        (35, "End"),
        (36, "Home"),
        (37, "←"),
        (39, "→"),
        (46, "Delete"),
    ];
}
#[cfg(not(windows))]
mod layout {
    use super::*;
    pub const HOLD: [HoldKey; 3] = [
        HoldKey::new("rightAlt", 61, "右 ⌥"),
        HoldKey::new("fn", 63, "Fn"),
        HoldKey::new("rightCmd", 54, "右 ⌘"),
    ];
    pub const MASKS: &[(u32, u8, &str)] = &[
        (59, CTRL, "左 ⌃"),
        (62, CTRL, "右 ⌃"),
        (58, ALT, "左 ⌥"),
        (61, ALT, "右 ⌥"),
        (56, SHIFT, "左 ⇧"),
        (60, SHIFT, "右 ⇧"),
        (55, META, "左 ⌘"),
        (54, META, "右 ⌘"),
        (63, crate::FN, "Fn"),
    ];
    pub const ACTIONS: &[(u32, Special, &str)] = &[
        (48, Special::Tab, "Tab"),
        (36, Special::Enter, "Enter"),
        (76, Special::Enter, "Enter"),
        (53, Special::Escape, "Esc"),
        (126, Special::Up, "↑"),
        (125, Special::Down, "↓"),
    ];
    pub const DIGITS: [u32; 9] = [18, 19, 20, 21, 23, 22, 26, 28, 25];
    pub const EXTRAS: &[(u32, &str)] = &[];
}
pub fn hold_keys() -> &'static [HoldKey] {
    &layout::HOLD
}
/// Keep the default shortcuts in sync with the platform's preset names and codes.
pub fn default_shortcuts() -> (HoldKey, HoldKey) {
    let tap = if cfg!(windows) { 1 } else { 2 };
    (layout::HOLD[0], layout::HOLD[tap])
}
pub fn modifier(native: u32) -> Option<(u8, &'static str)> {
    layout::MASKS
        .iter()
        .find(|entry| entry.0 == native)
        .map(|&(_, mask, name)| (mask, name))
}
pub fn special(native: u32) -> Option<Special> {
    if let Some(&(_, action, _)) = layout::ACTIONS.iter().find(|a| a.0 == native) {
        return Some(action);
    }
    layout::DIGITS
        .iter()
        .position(|&key| key == native)
        .map(|i| Special::Digit((i + 1) as u8))
}
pub fn is_function_key(native: u32) -> bool {
    cfg!(windows) && (112..136).contains(&native)
}
pub(crate) fn label(native: u32) -> Option<&'static str> {
    layout::ACTIONS
        .iter()
        .find(|a| a.0 == native)
        .map(|a| a.2)
        .or_else(|| layout::EXTRAS.iter().find(|a| a.0 == native).map(|a| a.1))
}
pub fn mods_prefix(mask: u8) -> String {
    let labels = if cfg!(target_os = "macos") {
        ["⌃", "⌥", "⇧", "⌘"]
    } else {
        ["Ctrl+", "Alt+", "Shift+", "Win+"]
    };
    [CTRL, ALT, SHIFT, META]
        .into_iter()
        .zip(labels)
        .filter_map(|(bit, text)| (mask & bit != 0).then_some(text))
        .collect()
}
pub fn key_name(event: &crate::KeyEvent) -> String {
    let key = event.code;
    if is_function_key(key) {
        return format!("F{}", key - 111);
    }
    let named = match key {
        crate::MOUSE_X2 => Some("鼠标侧键（前进）"),
        crate::MOUSE_X1 => Some("鼠标侧键（后退）"),
        crate::MOUSE_MIDDLE => Some("鼠标中键"),
        _ => modifier(key).map(|(_, name)| name).or_else(|| label(key)),
    };
    if let Some(text) = named {
        return text.into();
    }
    let printable: String = event
        .chars
        .as_deref()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let text = printable.trim();
    if text.is_empty() {
        format!("#{key}")
    } else {
        text.to_uppercase()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preset_labels_agree_with_modifiers_and_digits_are_one_based() {
        for key in hold_keys() {
            assert_eq!(modifier(key.code).unwrap().1, key.name);
        }
        for (i, &key) in layout::DIGITS.iter().enumerate() {
            assert_eq!(special(key), Some(Special::Digit(1 + i as u8)));
        }
        assert_eq!(special(u32::MAX), None);
    }
    #[cfg(windows)]
    #[test]
    fn function_boundaries_and_prefix_order() {
        for (code, name) in [(111, "#111"), (112, "F1"), (135, "F24"), (136, "#136")] {
            let event = crate::KeyEvent {
                code,
                kind: crate::KeyKind::Down,
                mods: 0,
                repeat: false,
                chars: None,
            };
            assert_eq!(key_name(&event), name);
        }
        assert_eq!(
            mods_prefix(META | CTRL | SHIFT | ALT),
            "Ctrl+Alt+Shift+Win+"
        );
    }
}
