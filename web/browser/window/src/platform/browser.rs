//! DOM peripherals outside of winit's event model. Only the game worker
//! handles these events. Authentication, simulation and saves do not use them.
use crate::keyboard::KeyCode;
use serde::Deserialize;
use std::cell::{Cell, RefCell};

#[derive(Clone, Deserialize)]
pub struct Gamepad {
    pub name: String,
    pub vendor: Option<u16>,
    pub product: Option<u16>,
    pub buttons: u32,
    pub left: [f32; 2],
    pub right: [f32; 2],
    pub triggers: [f32; 2],
}

thread_local! {
    static PAD: RefCell<Option<Gamepad>> = const { RefCell::new(None) };
    static PAD_REMOVED: Cell<bool> = const { Cell::new(false) };
    static PASTE: RefCell<Option<String>> = const { RefCell::new(None) };
    pub(crate) static VSYNC: Cell<bool> = const { Cell::new(true) };
}

/// The worker still yields for input when it is not waiting for repaint.
pub fn set_vsync(enabled: bool) {
    VSYNC.set(enabled);
}

/// Wait until the page can hand control to the game. The canvas can render
/// behind the loading page while the last offline files are arriving.
pub fn wait_for_page() {
    // SAFETY: Only the window thread calls this import. It takes no pointers.
    unsafe { window_wait_for_page() }
}

pub(crate) fn set_gamepad(pad: Option<Gamepad>) {
    if pad.is_none() && PAD.with_borrow(Option::is_some) {
        PAD_REMOVED.set(true);
    }
    PAD.set(pad);
}

pub fn gamepad() -> Option<Gamepad> {
    // A replacement can arrive in the same input batch. Give the game one
    // poll to cancel held actions before it reads the new controller.
    if PAD_REMOVED.replace(false) {
        return None;
    }
    PAD.with_borrow(Clone::clone)
}

pub(crate) fn with_paste(text: String, dispatch: impl FnOnce()) {
    PASTE.set(Some(text));
    dispatch();
    PASTE.set(None);
}

/// Never asks for permission to read the clipboard. Only the DOM paste
/// event currently being sent to the application carries any clipboard data.
pub fn paste_text() -> Option<String> {
    PASTE.with_borrow(Clone::clone)
}

#[link(wasm_import_module = "horizon_window")]
unsafe extern "C" {
    fn window_wait_for_page();
    fn window_copy(ptr: *const u8, len: usize);
    fn window_rumble(millis: u32, strong: f32, weak: f32);
    fn window_shortcuts(ptr: *const u8, len: usize);
}

/// The DOM has to decide whether to cancel an accelerator synchronously,
/// before the worker can process its key event.
#[derive(Default)]
pub struct KeyboardShortcuts {
    pub plain: Vec<KeyCode>,
    pub combinable: Vec<KeyCode>,
    pub control: Vec<KeyCode>,
    pub editing: bool,
    pub rebinding: bool,
}

impl KeyboardShortcuts {
    pub fn publish(self) {
        // Winit names physical keys after KeyboardEvent.code, except for
        // the two Meta keys. This is the inverse of the web input table.
        let codes = |keys: Vec<KeyCode>| {
            keys.into_iter()
                .map(|key| match key {
                    KeyCode::SuperLeft => "MetaLeft".into(),
                    KeyCode::SuperRight => "MetaRight".into(),
                    _ => format!("{key:?}"),
                })
                .collect::<Vec<String>>()
        };
        let bytes = serde_json::json!({
            "plain": codes(self.plain),
            "combinable": codes(self.combinable),
            "control": codes(self.control),
            "editing": self.editing,
            "rebinding": self.rebinding,
        })
        .to_string();
        // SAFETY: The host reads the encoded shortcuts before returning.
        unsafe { window_shortcuts(bytes.as_ptr(), bytes.len()) }
    }
}

pub fn copy_text(text: &str) {
    // SAFETY: The host copies the UTF-8 text before returning to WASM.
    unsafe { window_copy(text.as_ptr(), text.len()) }
}

pub fn rumble(millis: u32, strong: f32, weak: f32) {
    unsafe { window_rumble(millis, strong, weak) }
}
