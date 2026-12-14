//! Restore the Windows layout's text for Ctrl+Alt+Q.

use egui::{Event, Key, RawInput};

/// egui-winit stores keyboard focus from events separately from the viewport's
/// focus snapshot. On Windows these may temporarily disagree (e.g. after a
/// native activation/menu transition). A focused TextEdit accepts text even
/// when RawInput::focused is false, but hides its caret.
#[cfg(windows)]
pub(super) struct NativeFocus {
    hwnd: Option<isize>,
    reported_disagreement: bool,
}

#[cfg(windows)]
impl NativeFocus {
    pub(super) fn new(cc: &eframe::CreationContext<'_>) -> Self {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|handle| match handle.as_raw() {
                RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
                _ => None,
            });
        Self {
            hwnd,
            reported_disagreement: false,
        }
    }

    /// Repair only a false negative confirmed by Win32. Never activate a
    /// background window or move focus away from a native menu/dialog.
    pub(super) fn reconcile(&mut self, input: &mut RawInput) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GUI_INMENUMODE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GUITHREADINFO,
            GetForegroundWindow, GetGUIThreadInfo,
        };
        let viewport_unfocused = input
            .viewports
            .get(&input.viewport_id)
            .is_some_and(|viewport| viewport.focused == Some(false));
        if input.focused && !viewport_unfocused {
            self.reported_disagreement = false;
            return;
        }
        let Some(hwnd) = self.hwnd else {
            return;
        };
        let hwnd = HWND(hwnd as *mut _);
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: hwnd belongs to this window, and info is an initialized
        // Win32 buffer. These APIs only query OS state.
        let (foreground, valid) = unsafe {
            (
                GetForegroundWindow() == hwnd,
                GetGUIThreadInfo(0, &mut info).is_ok(),
            )
        };
        let native_menu = valid
            && info.flags.0 & (GUI_INMENUMODE.0 | GUI_SYSTEMMENUMODE.0 | GUI_POPUPMENUMODE.0) != 0;
        let native_focus = foreground
            && valid
            && info.hwndActive == hwnd
            && info.hwndFocus == hwnd
            && !native_menu;
        let corrected = repair_false_negative_focus(input, native_focus);
        let keyboard_input = input.events.iter().any(|event| {
            matches!(
                event,
                Event::Key { pressed: true, .. } | Event::Text(_) | Event::Ime(_)
            )
        });
        if (corrected || keyboard_input) && !self.reported_disagreement {
            // Diagnostics contain only focus flags, never keys or message text.
            log::warn!(
                "windows keyboard focus: foreground={foreground} native_focus={native_focus} native_menu={native_menu} corrected={corrected}"
            );
            self.reported_disagreement = true;
        }
    }
}

/// Keep both egui focus representations consistent when the real window has
/// the keyboard. Leave all text, shortcuts and IME events untouched.
#[cfg(any(windows, test))]
fn repair_false_negative_focus(input: &mut RawInput, native_focus: bool) -> bool {
    if !native_focus || input.viewport_id != egui::ViewportId::ROOT {
        return false;
    }
    let raw_unfocused = !input.focused;
    let viewport_unfocused = input
        .viewports
        .get(&input.viewport_id)
        .is_some_and(|viewport| viewport.focused == Some(false));
    if !raw_unfocused && !viewport_unfocused {
        return false;
    }
    input.focused = true;
    if let Some(viewport) = input.viewports.get_mut(&input.viewport_id) {
        viewport.focused = Some(true);
    }
    if raw_unfocused
        && !matches!(
            input
                .events
                .iter()
                .rev()
                .find(|event| matches!(event, Event::WindowFocused(_))),
            Some(Event::WindowFocused(true))
        )
    {
        input.events.push(Event::WindowFocused(true));
    }
    true
}
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW, ToUnicodeEx, VK_CONTROL, VK_LCONTROL,
    VK_LMENU, VK_MENU,
};

#[cfg(windows)]
pub(super) fn restore_at(input: &mut RawInput) {
    restore_at_if(input, layout_types_at);
}

fn restore_at_if(input: &mut RawInput, layout_types_at: impl Fn() -> bool) {
    for index in (0..input.events.len()).rev() {
        if matches!(
            &input.events[index],
            Event::Key {
                physical_key: Some(Key::Q),
                pressed: true,
                modifiers,
                ..
            } if modifiers.ctrl && modifiers.alt && !modifiers.shift
        ) && !matches!(input.events.get(index + 1), Some(Event::Text(_)))
            && layout_types_at()
        {
            // egui-winit leaves the key event but drops its text when Ctrl is down.
            input.events.insert(index + 1, Event::Text("@".into()));
        }
    }
}

#[cfg(windows)]
fn layout_types_at() -> bool {
    const PHYSICAL_Q: u32 = 0x10;
    // Ask Windows about the same physical key and the event's modifiers without
    // changing the dead-key state or relying on which modifiers are still held.
    let mut state = [0; 256];
    for key in [VK_CONTROL, VK_LCONTROL, VK_MENU, VK_LMENU] {
        state[usize::from(key)] = 0x80;
    }
    let mut text = [0; 8];
    // SAFETY: Both arrays are initialized and valid for the lengths used by Win32.
    let length = unsafe {
        let layout = GetKeyboardLayout(0);
        let key = MapVirtualKeyExW(PHYSICAL_Q, MAPVK_VSC_TO_VK_EX, layout);
        ToUnicodeEx(
            key,
            PHYSICAL_Q,
            state.as_ptr(),
            text.as_mut_ptr(),
            text.len() as i32,
            1 << 2,
            layout,
        )
    };
    length == 1 && text[0] == u16::from(b'@')
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Modifiers;

    #[test]
    fn native_focus_repairs_stale_raw_and_viewport_focus_without_losing_text() {
        let mut input = RawInput {
            focused: false,
            events: vec![Event::WindowFocused(false), Event::Text("abc".into())],
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .focused = Some(false);
        assert!(repair_false_negative_focus(&mut input, true));
        assert!(input.focused);
        assert_eq!(input.viewports[&egui::ViewportId::ROOT].focused, Some(true));
        assert_eq!(
            input.events,
            [
                Event::WindowFocused(false),
                Event::Text("abc".into()),
                Event::WindowFocused(true),
            ]
        );
        assert!(!repair_false_negative_focus(&mut input, true));
    }

    #[test]
    fn no_native_focus_does_not_fake_a_focus_gain() {
        let mut input = RawInput {
            focused: false,
            events: vec![Event::WindowFocused(false)],
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .focused = Some(false);
        assert!(!repair_false_negative_focus(&mut input, false));
        assert!(!input.focused);
        assert_eq!(
            input.viewports[&egui::ViewportId::ROOT].focused,
            Some(false)
        );
        assert_eq!(input.events, [Event::WindowFocused(false)]);
    }

    #[test]
    fn native_focus_repairs_only_the_stale_viewport_when_raw_is_already_focused() {
        let mut input = RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .focused = Some(false);
        assert!(input.focused);
        assert!(repair_false_negative_focus(&mut input, true));
        assert_eq!(input.viewports[&egui::ViewportId::ROOT].focused, Some(true));
        assert!(input.events.is_empty());
    }

    #[test]
    fn ctrl_alt_q_enters_one_at_sign_in_the_focused_field() {
        let mut text = String::new();
        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.quit_shortcuts.clear());
        let field = egui::Id::unique("alt-q-text");
        ctx.memory_mut(|memory| memory.request_focus(field));

        let modifiers = Modifiers::CTRL | Modifiers::ALT | Modifiers::COMMAND;
        let mut input = RawInput {
            events: vec![
                Event::ModifiersChanged(modifiers),
                Event::Key {
                    key: Key::Q,
                    physical_key: Some(Key::Q),
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
            ],
            ..Default::default()
        };
        restore_at_if(&mut input, || true);
        // Also covers a backend that supplies the character itself.
        restore_at_if(&mut input, || true);

        let mut output = ctx.run_ui(input, |ui| {
            ui.add(egui::TextEdit::singleline(&mut text).id(field));
        });
        output.textures_delta.clear();
        assert_eq!(text, "@");
    }

    #[test]
    fn plain_ctrl_q_and_layouts_without_at_keep_their_input() {
        for (modifiers, layout_types_at) in [
            (Modifiers::CTRL | Modifiers::COMMAND, true),
            (Modifiers::CTRL | Modifiers::ALT | Modifiers::COMMAND, false),
        ] {
            let event = Event::Key {
                key: Key::Q,
                physical_key: Some(Key::Q),
                pressed: true,
                repeat: false,
                modifiers,
            };
            let mut input = RawInput {
                events: vec![event.clone()],
                ..Default::default()
            };
            restore_at_if(&mut input, || layout_types_at);
            assert_eq!(input.events, [event]);
        }
    }
}
