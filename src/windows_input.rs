//! Restore the Windows layout's text for Ctrl+Alt+Q, and the keyboard focus a
//! window loses while it opens.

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

    /// Reconcile the foreground root's real keyboard focus with egui. A
    /// foreground window can temporarily have no keyboard target at all.
    /// Restore that target only after a direct user interaction, never while
    /// another native control, menu, dialog or move/resize loop owns focus.
    pub(super) fn reconcile(&mut self, input: &mut RawInput) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GUI_INMENUMODE, GUI_INMOVESIZE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GUITHREADINFO,
            GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
        };
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetActiveWindow, GetFocus, SetFocus,
        };

        if input.viewport_id != egui::ViewportId::ROOT {
            return;
        }
        if !focus_repair_needed(input) {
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
        // Query our window's GUI thread rather than whichever thread happens
        // to be foreground when GetGUIThreadInfo(0) runs. GetFocus and
        // GetActiveWindow then confirm ownership on our UI thread.
        let (foreground, valid, active, focus) = unsafe {
            let foreground = GetForegroundWindow() == hwnd;
            let thread = GetWindowThreadProcessId(hwnd, None);
            let valid = thread != 0 && GetGUIThreadInfo(thread, &mut info).is_ok();
            (foreground, valid, GetActiveWindow(), GetFocus())
        };
        let busy = valid
            && info.flags.0
                & (GUI_INMENUMODE.0
                    | GUI_SYSTEMMENUMODE.0
                    | GUI_POPUPMENUMODE.0
                    | GUI_INMOVESIZE.0)
                != 0;
        let active_root = active == hwnd.0;
        let target = if focus == hwnd.0 {
            KeyboardTarget::Root
        } else if focus.is_null() && valid && info.hwndFocus.0.is_null() {
            KeyboardTarget::Missing
        } else {
            KeyboardTarget::Other
        };
        let interaction = input.events.iter().any(|event| {
            matches!(
                event,
                Event::Key { pressed: true, .. }
                    | Event::Text(_)
                    | Event::Ime(_)
                    | Event::PointerButton {
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        ..
                    }
            )
        });
        let action = focus_action(foreground, active_root, valid, busy, target, interaction);
        let restored = if action == FocusAction::RestoreNative {
            // Recheck immediately before the sole native mutation. SetFocus
            // does not activate a background window, and is only attempted
            // for a missing keyboard target in the active root.
            unsafe {
                if GetForegroundWindow() == hwnd
                    && GetActiveWindow() == hwnd.0
                    && GetFocus().is_null()
                {
                    SetFocus(hwnd.0);
                    GetFocus() == hwnd.0 && GetForegroundWindow() == hwnd
                } else {
                    false
                }
            }
        } else {
            false
        };
        let corrected =
            repair_false_negative_focus(input, action == FocusAction::RepairEgui || restored);
        if (corrected || interaction) && !self.reported_disagreement {
            // Only focus flags; never keystrokes, text or window titles.
            log::warn!(
                "windows keyboard focus: foreground={foreground} active_root={active_root} gui_valid={valid} native_busy={busy} target={target:?} action={action:?} restored={restored} corrected={corrected}"
            );
            self.reported_disagreement = true;
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyboardTarget {
    Root,
    Missing,
    Other,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusAction {
    None,
    RepairEgui,
    RestoreNative,
}

/// No focus stealing: native restoration requires confirmed missing focus
/// in our active foreground root, a valid GUI snapshot and user interaction.
#[cfg(any(windows, test))]
fn focus_action(
    foreground: bool,
    active_root: bool,
    gui_valid: bool,
    busy: bool,
    target: KeyboardTarget,
    interaction: bool,
) -> FocusAction {
    if !foreground || !active_root || !gui_valid || busy {
        return FocusAction::None;
    }
    match target {
        KeyboardTarget::Root => FocusAction::RepairEgui,
        KeyboardTarget::Missing if interaction => FocusAction::RestoreNative,
        KeyboardTarget::Missing | KeyboardTarget::Other => FocusAction::None,
    }
}

#[cfg(any(windows, test))]
fn latest_focus_event(input: &RawInput) -> Option<bool> {
    input.events.iter().rev().find_map(|event| match event {
        Event::WindowFocused(focused) => Some(*focused),
        _ => None,
    })
}

#[cfg(any(windows, test))]
fn focus_repair_needed(input: &RawInput) -> bool {
    !input.focused
        || input
            .viewports
            .get(&input.viewport_id)
            .is_some_and(|viewport| viewport.focused == Some(false))
        || latest_focus_event(input) == Some(false)
}

/// Keep both egui focus representations and the latest focus event consistent
/// when the real window has the keyboard. Leave text, shortcuts and IME intact.
#[cfg(any(windows, test))]
fn repair_false_negative_focus(input: &mut RawInput, native_focus: bool) -> bool {
    if !native_focus || input.viewport_id != egui::ViewportId::ROOT || !focus_repair_needed(input) {
        return false;
    }
    let raw_unfocused = !input.focused;
    let last_event = latest_focus_event(input);
    input.focused = true;
    if let Some(viewport) = input.viewports.get_mut(&input.viewport_id) {
        viewport.focused = Some(true);
    }
    if last_event == Some(false) || (raw_unfocused && last_event != Some(true)) {
        input.events.push(Event::WindowFocused(true));
    }
    true
}

#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetFocus, GetKeyboardLayout, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW, SetFocus,
    ToUnicodeEx, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_MENU,
};

#[cfg(windows)]
pub(super) fn restore_at(input: &mut RawInput) {
    restore_at_if(input, layout_types_at);
}

/// Gives the keyboard focus to `window` when it is this thread's active window
/// and nothing has the focus.
///
/// Opening maximized shows and hides the window before its first frame. The
/// hide takes the focus but leaves the window active, so showing it again
/// activates nothing and the focus stays empty. Windows then sends each key as
/// a system key, which types its character and also plays the error sound.
#[cfg(windows)]
pub(super) fn restore_focus(window: isize) {
    let window = window as windows_sys::Win32::Foundation::HWND;
    // SAFETY: these read and set this thread's own focus. A handle that is not
    // its active window is left alone.
    unsafe {
        if !window.is_null() && GetActiveWindow() == window && GetFocus().is_null() {
            SetFocus(window);
        }
    }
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

    /// An active window with no keyboard focus, as opening hidden and maximized
    /// leaves it, gets the focus back.
    #[cfg(windows)]
    #[test]
    fn an_active_window_without_the_keyboard_focus_gets_it_back() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_SHOW, ShowWindow, WS_EX_LAYERED, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;

        // SAFETY: the window is created, used and destroyed on this thread. A
        // layered window without attributes is never drawn.
        unsafe {
            let window = CreateWindowExW(
                WS_EX_LAYERED,
                w!("STATIC"),
                w!("focus test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _ = ShowWindow(window, SW_SHOW);
            SetActiveWindow(window.0);
            // Whether hiding a window takes its focus depends on the desktop:
            // CI's keeps it. Dropping it here gives the same state everywhere.
            SetFocus(std::ptr::null_mut());
            assert_eq!(GetActiveWindow(), window.0, "the window is active");
            assert!(GetFocus().is_null(), "and nothing has the focus");

            restore_focus(window.0 as isize);
            assert_eq!(GetFocus(), window.0);

            DestroyWindow(window).unwrap();
        }
    }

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
    fn native_focus_restores_missing_target_only_after_user_interaction() {
        use FocusAction::*;
        use KeyboardTarget::*;
        assert_eq!(
            focus_action(true, true, true, false, Missing, true),
            RestoreNative
        );
        assert_eq!(focus_action(true, true, true, false, Missing, false), None);
        assert_eq!(
            focus_action(true, true, true, false, Root, false),
            RepairEgui
        );
        assert_eq!(focus_action(true, true, true, false, Other, true), None);
    }

    #[test]
    fn native_focus_never_restores_background_or_busy_native_windows() {
        use FocusAction::*;
        use KeyboardTarget::*;
        for target in [Root, Missing, Other] {
            assert_eq!(focus_action(false, true, true, false, target, true), None);
            assert_eq!(focus_action(true, false, true, false, target, true), None);
            assert_eq!(focus_action(true, true, false, false, target, true), None);
            assert_eq!(focus_action(true, true, true, true, target, true), None);
        }
    }

    #[test]
    fn native_focus_repairs_a_stale_loss_event_even_with_true_focus_flags() {
        let mut input = RawInput {
            events: vec![Event::WindowFocused(false), Event::Text("abc".into())],
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .focused = Some(true);
        assert!(repair_false_negative_focus(&mut input, true));
        assert_eq!(latest_focus_event(&input), Some(true));
        assert!(input.focused);
        assert_eq!(input.events[1], Event::Text("abc".into()));
        assert!(!repair_false_negative_focus(&mut input, true));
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
