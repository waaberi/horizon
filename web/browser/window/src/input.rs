use super::{KeyEventExtra, CANVAS};
use crate::event::{
    DeviceEvent, DeviceId, ElementState, Event, KeyEvent, MouseButton, MouseScrollDelta,
    TouchPhase, WindowEvent,
};
use crate::keyboard::{Key, KeyLocation, ModifiersState, PhysicalKey, SmolStr};
use crate::platform::browser;
use crate::window::WindowId;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum InputEvent {
    Resize(u32, u32),
    Focus(bool),
    Cursor(f64, f64),
    Motion(f64, f64),
    Button(u16, bool),
    Wheel(f32, f32),
    Key(String, String, bool, bool, u8, u8),
    Text(String),
    Paste(String),
    Pad(Option<browser::Gamepad>),
    Close,
}

#[derive(Default)]
pub(super) struct Input {
    modifiers: ModifiersState,
}

fn state(pressed: bool) -> ElementState {
    if pressed {
        ElementState::Pressed
    } else {
        ElementState::Released
    }
}

impl Input {
    pub(super) fn dispatch<T: 'static>(&mut self, bytes: &[u8], mut emit: impl FnMut(Event<T>)) {
        let device_id = DeviceId::dummy();
        let window = |event| Event::WindowEvent {
            window_id: WindowId(CANVAS),
            event,
        };
        let events =
            serde_json::from_slice::<Vec<InputEvent>>(bytes).expect("invalid browser event batch");
        for event in events {
            let event = match event {
                InputEvent::Resize(w, h) => WindowEvent::Resized((w, h).into()),
                InputEvent::Focus(focused) => {
                    if !focused {
                        self.modifiers = ModifiersState::empty();
                    }
                    WindowEvent::Focused(focused)
                }
                InputEvent::Cursor(x, y) => WindowEvent::CursorMoved {
                    device_id,
                    position: (x, y).into(),
                },
                InputEvent::Motion(x, y) => {
                    emit(Event::DeviceEvent {
                        device_id,
                        event: DeviceEvent::MouseMotion { delta: (x, y) },
                    });
                    continue;
                }
                InputEvent::Button(n, down) => WindowEvent::MouseInput {
                    device_id,
                    state: state(down),
                    button: match n {
                        0 => MouseButton::Left,
                        1 => MouseButton::Middle,
                        2 => MouseButton::Right,
                        3 => MouseButton::Back,
                        4 => MouseButton::Forward,
                        other => MouseButton::Other(other),
                    },
                },
                InputEvent::Wheel(x, y) => WindowEvent::MouseWheel {
                    device_id,
                    delta: MouseScrollDelta::LineDelta(x, y),
                    phase: TouchPhase::Moved,
                },
                InputEvent::Key(code, key, down, repeat, location, mods) => {
                    let mut modifiers = ModifiersState::empty();
                    modifiers.set(ModifiersState::SHIFT, mods & 1 != 0);
                    modifiers.set(ModifiersState::CONTROL, mods & 2 != 0);
                    modifiers.set(ModifiersState::ALT, mods & 4 != 0);
                    modifiers.set(ModifiersState::SUPER, mods & 8 != 0);
                    if modifiers != self.modifiers {
                        self.modifiers = modifiers;
                        emit(window(WindowEvent::ModifiersChanged(modifiers.into())));
                    }
                    let logical_key = Key::from_key_attribute_value(&key);
                    let text = logical_key.to_text().filter(|_| down).map(SmolStr::new);
                    let key_without_modifiers = match &logical_key {
                        Key::Character(s) => Key::Character(s.to_lowercase().into()),
                        _ => logical_key.clone(),
                    };
                    let event = KeyEvent {
                        physical_key: PhysicalKey::from_key_code_attribute_value(&code),
                        logical_key,
                        state: state(down),
                        repeat,
                        location: match location {
                            1 => KeyLocation::Left,
                            2 => KeyLocation::Right,
                            3 => KeyLocation::Numpad,
                            _ => KeyLocation::Standard,
                        },
                        platform_specific: KeyEventExtra {
                            text_with_all_modifiers: text.clone(),
                            key_without_modifiers,
                        },
                        text,
                    };
                    WindowEvent::KeyboardInput {
                        device_id,
                        event,
                        is_synthetic: false,
                    }
                }
                InputEvent::Pad(pad) => {
                    browser::set_gamepad(pad);
                    continue;
                }
                InputEvent::Paste(text) => {
                    // Browser paste supplies clipboard data and shortcut together.
                    // Ctrl+V itself is suppressed on the DOM side.
                    let modifiers = self.modifiers;
                    if !modifiers.control_key() {
                        emit(window(WindowEvent::ModifiersChanged(
                            ModifiersState::CONTROL.into(),
                        )));
                    }
                    let key = Key::Character("v".into());
                    let event = KeyEvent {
                        physical_key: PhysicalKey::Code(crate::keyboard::KeyCode::KeyV),
                        logical_key: key.clone(),
                        state: ElementState::Pressed,
                        repeat: false,
                        location: KeyLocation::Standard,
                        platform_specific: KeyEventExtra {
                            text_with_all_modifiers: None,
                            key_without_modifiers: key,
                        },
                        text: None,
                    };
                    browser::with_paste(text, || {
                        emit(window(WindowEvent::KeyboardInput {
                            device_id,
                            event: event.clone(),
                            is_synthetic: false,
                        }));
                    });
                    emit(window(WindowEvent::KeyboardInput {
                        device_id,
                        event: KeyEvent {
                            state: ElementState::Released,
                            ..event
                        },
                        is_synthetic: false,
                    }));
                    if !modifiers.control_key() {
                        emit(window(WindowEvent::ModifiersChanged(modifiers.into())));
                    }
                    continue;
                }
                InputEvent::Text(text) => WindowEvent::Ime(crate::event::Ime::Commit(text)),
                InputEvent::Close => WindowEvent::CloseRequested,
            };
            emit(window(event));
        }
    }
}
