//! The same ApplicationHandler path the game uses, without a renderer or assets.
use winit::{
    application::ApplicationHandler,
    event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    platform::browser,
    window::{CursorGrabMode, Window, WindowId},
};

#[derive(Default)]
struct Probe {
    window: Option<Window>,
    pad: bool,
    free_frames: u8,
}

impl ApplicationHandler for Probe {
    fn resumed(&mut self, target: &ActiveEventLoop) {
        let attrs = Window::default_attributes().with_title("Window input ✓");
        self.window = Some(target.create_window(attrs).unwrap());
        browser::KeyboardShortcuts {
            plain: vec![KeyCode::Escape],
            editing: true,
            ..Default::default()
        }
        .publish();
    }

    fn window_event(&mut self, target: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let window = self.window.as_ref().unwrap();
        match event {
            WindowEvent::RedrawRequested => {
                println!("frame");
                if self.free_frames > 0 {
                    self.free_frames -= 1;
                    if self.free_frames == 0 {
                        browser::set_vsync(true);
                    }
                    window.request_redraw();
                }
            }
            WindowEvent::Resized(size) => println!(
                "size {}x{} @{}",
                size.width,
                size.height,
                window.scale_factor()
            ),
            WindowEvent::CursorMoved { position, .. } => {
                println!("cursor {},{}", position.x, position.y)
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state,
                ..
            } => println!("click {state:?}"),
            WindowEvent::MouseWheel {
                delta: MouseScrollDelta::LineDelta(_, y),
                ..
            } if y > 0. => println!("wheel up"),
            WindowEvent::ModifiersChanged(mods) if mods.state().shift_key() => println!("shift"),
            WindowEvent::Ime(winit::event::Ime::Commit(text)) => println!("commit {text}"),
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                println!("{code:?} {:?}", event.state);
                if event.state == ElementState::Released {
                    return;
                }
                match code {
                    KeyCode::KeyP => window.set_cursor_grab(CursorGrabMode::Locked).unwrap(),
                    KeyCode::Escape => window.set_cursor_grab(CursorGrabMode::None).unwrap(),
                    KeyCode::KeyV => println!("paste {}", browser::paste_text().unwrap()),
                    KeyCode::KeyU => {
                        browser::set_vsync(false);
                        self.free_frames = 8;
                        window.request_redraw();
                    }
                    KeyCode::Enter => target.exit(),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta: (x, y) } = event {
            println!("motion {x},{y}");
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        let pad = browser::gamepad();
        if self.pad == pad.is_some() {
            return;
        }
        self.pad = pad.is_some();
        if let Some(pad) = pad {
            println!(
                "pad {:?} {} {:?} {:?} {:?}",
                pad.vendor, pad.buttons, pad.left, pad.right, pad.triggers
            );
            browser::rumble(22, 0.3, 0.4);
        } else {
            println!("disconnected");
        }
    }
}

fn main() {
    EventLoop::new()
        .unwrap()
        .run_app(&mut Probe::default())
        .unwrap();
}
