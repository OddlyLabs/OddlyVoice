use super::{ComGuard, input_target};
use crate::{CaretContext, CaretContextProbe, InputTarget};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start, TextUnit_Character,
    UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ES_PASSWORD, GWL_STYLE, GetClassNameW, GetWindowLongPtrW, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, WM_GETTEXT, WM_GETTEXTLENGTH,
};

const BEFORE: usize = 12;
const AFTER: usize = 48;
const EM_GETSEL: u32 = 0x00B0;
const EM_GETPASSWORDCHAR: u32 = 0x00D2;

// A stalled provider must not accumulate threads or block listening and editing.
static PROBE_BUSY: AtomicBool = AtomicBool::new(false);

struct ProbeSlot;

impl Drop for ProbeSlot {
    fn drop(&mut self) {
        PROBE_BUSY.store(false, Ordering::Release);
    }
}

pub(crate) fn probe_caret_context(target: InputTarget) -> Option<CaretContextProbe> {
    if input_target() != Some(target) || PROBE_BUSY.swap(true, Ordering::AcqRel) {
        return None;
    }
    let slot = ProbeSlot;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("oddlyvoice-caret-context".into())
        .spawn(move || {
            let _slot = slot;
            if let Some(context) = query(target) {
                let _ = tx.send(context);
            }
        })
        .ok()?;
    Some(CaretContextProbe(rx))
}

fn query(target: InputTarget) -> Option<CaretContext> {
    if input_target() != Some(target) {
        return None;
    }
    let hwnd = HWND(target.focus as *mut _);
    if is_native_edit(hwnd) {
        let context = read_native_edit(hwnd)?;
        return (input_target() == Some(target)).then_some(context);
    }
    unsafe {
        let com = ComGuard::init(COINIT_MULTITHREADED);
        if !com.0 {
            return None;
        }
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let element = automation.GetFocusedElement().ok()?;
        if !element.CurrentHasKeyboardFocus().ok()?.as_bool() {
            return None;
        }
        let context = read_context(&element)?;
        let current = automation.GetFocusedElement().ok()?;
        if !automation
            .CompareElements(&element, &current)
            .ok()?
            .as_bool()
            || input_target() != Some(target)
        {
            return None;
        }
        Some(context)
    }
}

fn is_native_edit(hwnd: HWND) -> bool {
    let mut class = [0; 8];
    let len = unsafe { GetClassNameW(hwnd, &mut class) };
    len == 4
        && class[..4]
            .iter()
            .copied()
            .zip(b"edit")
            .all(|(u, b)| u8::try_from(u).is_ok_and(|u| u.eq_ignore_ascii_case(b)))
}

fn read_native_edit(hwnd: HWND) -> Option<CaretContext> {
    // The legacy Edit control may not implement UI Automation's TextPattern.
    // Its text message can only read from the start, so cap the temporary buffer.
    let send = |msg, wp, lp| {
        let mut result = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                msg,
                WPARAM(wp),
                LPARAM(lp),
                SMTO_ABORTIFHUNG,
                25,
                Some(&mut result),
            )
        };
        (ok.0 != 0).then_some(result)
    };
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    if style & ES_PASSWORD as isize != 0 || send(EM_GETPASSWORDCHAR, 0, 0)? != 0 {
        return None;
    }
    let length = send(WM_GETTEXTLENGTH, 0, 0)?;
    if length > 4096 {
        return None;
    }
    let selection = send(EM_GETSEL, 0, 0)?;
    let start = selection & 0xffff;
    let end = (selection >> 16) & 0xffff;
    let mut text = vec![0u16; length + 2];
    let read = send(WM_GETTEXT, text.len(), text.as_mut_ptr() as isize)?;
    if start > end || end > read || read > length || send(EM_GETSEL, 0, 0)? != selection {
        return None;
    }
    Some(CaretContext {
        before: String::from_utf16_lossy(&text[start.saturating_sub(BEFORE)..start]),
        after: String::from_utf16_lossy(&text[end..read.min(end + AFTER)]),
    })
}

fn read_context(element: &IUIAutomationElement) -> Option<CaretContext> {
    unsafe {
        if element.CurrentIsPassword().ok()?.as_bool() {
            return None;
        }
        let pattern: IUIAutomationTextPattern =
            element.GetCurrentPatternAs(UIA_TextPatternId).ok()?;
        let selection = pattern.GetSelection().ok()?;
        if selection.Length().ok()? != 1 {
            return None;
        }
        // Skip the selected text itself, since typing replaces it.
        let range = selection.GetElement(0).ok()?;
        let left = range.Clone().ok()?;
        left.MoveEndpointByRange(
            TextPatternRangeEndpoint_End,
            &range,
            TextPatternRangeEndpoint_Start,
        )
        .ok()?;
        range
            .MoveEndpointByRange(
                TextPatternRangeEndpoint_Start,
                &range,
                TextPatternRangeEndpoint_End,
            )
            .ok()?;
        range
            .MoveEndpointByUnit(
                TextPatternRangeEndpoint_End,
                TextUnit_Character,
                AFTER as i32,
            )
            .ok()?;
        let after = range.GetText(AFTER as i32).ok()?.to_string();
        left.MoveEndpointByUnit(
            TextPatternRangeEndpoint_Start,
            TextUnit_Character,
            -(BEFORE as i32),
        )
        .ok()?;
        let before = left.GetText(AFTER as i32).ok()?;
        if before.len() >= AFTER {
            return None;
        }
        Some(CaretContext {
            before: before.to_string(),
            after,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_POPUP,
    };
    use windows::core::w;

    const EM_SETSEL: u32 = 0x00B1;

    struct Edit(HWND);

    impl Edit {
        fn new(style: WINDOW_STYLE) -> Self {
            Self(unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("Edit"),
                    w!("左边。替换右边"),
                    WS_POPUP | style,
                    0,
                    0,
                    300,
                    50,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("create a hidden edit control")
            })
        }

        fn select(&self, start: usize, end: isize) {
            unsafe {
                SendMessageW(self.0, EM_SETSEL, Some(WPARAM(start)), Some(LPARAM(end)));
            }
        }
    }

    impl Drop for Edit {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    #[test]
    fn reads_native_edit_caret_and_selection_without_reading_passwords() {
        let edit = Edit::new(WINDOW_STYLE(0));
        assert!(is_native_edit(edit.0));
        for (start, end, before, after) in [
            (3, 3, "左边。", "替换右边"),
            (3, 5, "左边。", "右边"),
            (7, 7, "左边。替换右边", ""),
        ] {
            edit.select(start, end);
            let context = read_native_edit(edit.0).expect("read native edit selection");
            assert_eq!(
                (context.before.as_str(), context.after.as_str()),
                (before, after)
            );
        }
        let password = Edit::new(WINDOW_STYLE(ES_PASSWORD as u32));
        assert!(read_native_edit(password.0).is_none());
    }
}
