//! Synchronous winit frontend on the WASI worker. The browser event loop
//! regains control on each frame through JS promise integration.
use crate::{
    cursor::NoCustomCursor,
    dpi::{PhysicalPosition, PhysicalSize, Position, Size},
    error::{EventLoopError, ExternalError, NotSupportedError},
    event::{Event, StartCause, WindowEvent},
    event_loop::{self, ControlFlow, DeviceEvents, EventLoopClosed},
    keyboard::{Key, KeyCode, NativeKeyCode, PhysicalKey, SmolStr},
    platform::browser,
    window::{
        Cursor, CursorGrabMode, CustomCursor, CustomCursorSource, Fullscreen, Icon, ImePurpose,
        ResizeDirection, Theme, UserAttentionType, WindowAttributes, WindowButtons, WindowLevel,
    },
};
use rwh_06::{HandleError, RawDisplayHandle, RawWindowHandle, WebDisplayHandle, WebWindowHandle};
use std::{
    cell::Cell,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
};

pub(crate) use crate::icon::NoIcon as PlatformIcon;
pub use crate::{web_device::DeviceId, web_error::OsError};
pub(crate) type PlatformCustomCursor = NoCustomCursor;
pub(crate) type PlatformCustomCursorSource = NoCustomCursor;
pub(crate) type PlatformSpecificWindowAttributes = ();
pub(crate) type PlatformSpecificEventLoopAttributes = ();

#[path = "input.rs"]
mod input;

#[link(wasm_import_module = "horizon_window")]
unsafe extern "C" {
    fn window_width() -> u32;
    fn window_height() -> u32;
    fn window_scale() -> f64;
    fn window_focused() -> bool;
    fn window_hidden() -> bool;
    fn window_fullscreen() -> bool;
    fn window_capture(capture: bool);
    fn window_expand(full: bool);
    fn window_cursor_visible(visible: bool);
    fn window_cursor_icon(ptr: *const u8, len: usize);
    fn window_title(ptr: *const u8, len: usize);
    fn window_frame(ptr: *mut u8, capacity: usize, vsync: bool) -> usize;
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(u64);

impl WindowId {
    pub const fn dummy() -> Self {
        Self(0)
    }
}
impl From<u64> for WindowId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}
impl From<WindowId> for u64 {
    fn from(id: WindowId) -> Self {
        id.0
    }
}
const CANVAS: WindowId = WindowId(1);

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub(crate) struct KeyEventExtra {
    pub text_with_all_modifiers: Option<SmolStr>,
    pub key_without_modifiers: Key,
}

// The DOM has no raw hardware scancode. Use the same stable codes for
// remapping as a native Linux session, without reading any device files.
include!(concat!(env!("OUT_DIR"), "/scancodes.rs"));

pub(crate) struct EventLoop<T> {
    active: event_loop::ActiveEventLoop,
    events: Receiver<T>,
    proxy: EventLoopProxy<T>,
}

pub(crate) struct EventLoopProxy<T>(Sender<T>);

impl<T> Clone for EventLoopProxy<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T> EventLoopProxy<T> {
    pub fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        self.0.send(event).map_err(|e| EventLoopClosed(e.0))
    }
}

impl<T: 'static> EventLoop<T> {
    pub fn new(_: &PlatformSpecificEventLoopAttributes) -> Result<Self, EventLoopError> {
        let (tx, events) = mpsc::channel();
        Ok(Self {
            active: event_loop::ActiveEventLoop {
                p: ActiveEventLoop::default(),
                _marker: Default::default(),
            },
            events,
            proxy: EventLoopProxy(tx),
        })
    }
    pub fn run(
        self,
        mut emit: impl FnMut(Event<T>, &event_loop::ActiveEventLoop),
    ) -> Result<(), EventLoopError> {
        let active = &self.active;
        emit(Event::NewEvents(StartCause::Init), active);
        emit(Event::Resumed, active);
        let mut buf = vec![0u8; 64 * 1024];
        let mut input = input::Input::default();
        while !active.exiting() {
            // SAFETY: The host writes at most the provided capacity, while
            // this task is suspended with exclusive ownership of the buffer.
            let n = unsafe { window_frame(buf.as_mut_ptr(), buf.len(), browser::VSYNC.get()) };
            // The worker returns -1 after a fatal presentation error. End
            // the loop through LoopExiting so the game can save and quit.
            if n == usize::MAX {
                active.exit();
                break;
            }
            emit(Event::NewEvents(StartCause::Poll), active);
            if n != 0 {
                input.dispatch(&buf[..n], |event| emit(event, active));
            }
            for event in self.events.try_iter() {
                emit(Event::UserEvent(event), active);
            }
            if active.p.redraw.swap(false, Ordering::Relaxed) && !active.exiting() {
                emit(
                    Event::WindowEvent {
                        window_id: crate::window::WindowId(CANVAS),
                        event: WindowEvent::RedrawRequested,
                    },
                    active,
                );
            }
            emit(Event::AboutToWait, active);
        }
        emit(Event::LoopExiting, active);
        Ok(())
    }
    pub fn window_target(&self) -> &event_loop::ActiveEventLoop {
        &self.active
    }
    pub fn create_proxy(&self) -> EventLoopProxy<T> {
        self.proxy.clone()
    }
}

#[derive(Default)]
pub(crate) struct ActiveEventLoop {
    exit: Cell<bool>,
    flow: Cell<ControlFlow>,
    redraw: Arc<AtomicBool>,
    window: Cell<bool>,
}

impl ActiveEventLoop {
    pub fn set_control_flow(&self, flow: ControlFlow) {
        self.flow.set(flow);
    }
    pub fn control_flow(&self) -> ControlFlow {
        self.flow.get()
    }
    pub fn exit(&self) {
        self.exit.set(true);
    }
    pub fn exiting(&self) -> bool {
        self.exit.get()
    }
    pub fn system_theme(&self) -> Option<Theme> {
        None
    }
    pub fn listen_device_events(&self, _: DeviceEvents) {}
    pub fn create_custom_cursor(&self, src: CustomCursorSource) -> CustomCursor {
        CustomCursor { inner: src.inner }
    }
    pub fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle
    }
    pub fn primary_monitor(&self) -> Option<MonitorHandle> {
        Some(MonitorHandle)
    }
    pub fn available_monitors(&self) -> [MonitorHandle; 1] {
        [MonitorHandle]
    }
    pub fn raw_display_handle_rwh_06(&self) -> Result<RawDisplayHandle, HandleError> {
        self.owned_display_handle().raw_display_handle_rwh_06()
    }
}

#[derive(Clone)]
pub(crate) struct OwnedDisplayHandle;
impl OwnedDisplayHandle {
    pub fn raw_display_handle_rwh_06(&self) -> Result<RawDisplayHandle, HandleError> {
        Ok(WebDisplayHandle::new().into())
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonitorHandle;
impl MonitorHandle {
    pub fn position(&self) -> PhysicalPosition<i32> {
        PhysicalPosition::new(0, 0)
    }
    pub fn size(&self) -> PhysicalSize<u32> {
        unsafe { PhysicalSize::new(window_width(), window_height()) }
    }
    pub fn scale_factor(&self) -> f64 {
        unsafe { window_scale() }
    }
    pub fn name(&self) -> Option<String> {
        None
    }
    pub fn refresh_rate_millihertz(&self) -> Option<u32> {
        None
    }
    // The user agent controls display modes.
    pub fn video_modes(&self) -> std::iter::Empty<VideoModeHandle> {
        std::iter::empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum VideoModeHandle {}
impl VideoModeHandle {
    pub fn monitor(&self) -> MonitorHandle {
        match *self {}
    }
    pub fn size(&self) -> PhysicalSize<u32> {
        match *self {}
    }
    pub fn bit_depth(&self) -> u16 {
        match *self {}
    }
    pub fn refresh_rate_millihertz(&self) -> u32 {
        match *self {}
    }
}

pub(crate) struct Window {
    title: Mutex<String>,
    redraw: Arc<AtomicBool>,
}

fn unsupported<T>() -> Result<T, ExternalError> {
    Err(ExternalError::NotSupported(NotSupportedError::new()))
}

impl Window {
    pub fn new(
        target: &ActiveEventLoop,
        attr: WindowAttributes,
    ) -> Result<Self, crate::error::OsError> {
        if target.window.replace(true) {
            return Err(crate::error::OsError::new(
                line!(),
                file!(),
                OsError("one canvas per tab".into()),
            ));
        }
        let window = Self {
            title: Mutex::new(String::new()),
            redraw: target.redraw.clone(),
        };
        window.set_title(&attr.title);
        window.request_redraw();
        if attr.fullscreen.is_some() {
            window.set_fullscreen(attr.fullscreen);
        }
        Ok(window)
    }
    pub fn maybe_queue_on_main(&self, f: impl FnOnce(&Self)) {
        f(self);
    }
    pub fn maybe_wait_on_main<T>(&self, f: impl FnOnce(&Self) -> T) -> T {
        f(self)
    }
    pub fn raw_window_handle_rwh_06(&self) -> Result<RawWindowHandle, HandleError> {
        Ok(WebWindowHandle::new(CANVAS.0 as u32).into())
    }
    pub fn raw_display_handle_rwh_06(&self) -> Result<RawDisplayHandle, HandleError> {
        OwnedDisplayHandle.raw_display_handle_rwh_06()
    }
    pub fn id(&self) -> WindowId {
        CANVAS
    }
    pub fn request_redraw(&self) {
        self.redraw.store(true, Ordering::Relaxed);
    }
    pub fn inner_size(&self) -> PhysicalSize<u32> {
        MonitorHandle.size()
    }
    pub fn outer_size(&self) -> PhysicalSize<u32> {
        self.inner_size()
    }
    pub fn scale_factor(&self) -> f64 {
        MonitorHandle.scale_factor()
    }
    pub fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        Ok(MonitorHandle.position())
    }
    pub fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        self.inner_position()
    }
    pub fn primary_monitor(&self) -> Option<MonitorHandle> {
        Some(MonitorHandle)
    }
    pub fn current_monitor(&self) -> Option<MonitorHandle> {
        self.primary_monitor()
    }
    pub fn available_monitors(&self) -> [MonitorHandle; 1] {
        [MonitorHandle]
    }
    pub fn request_inner_size(&self, _: Size) -> Option<PhysicalSize<u32>> {
        Some(self.inner_size())
    }
    pub fn set_title(&self, title: &str) {
        *self.title.lock().unwrap() = title.to_owned();
        unsafe { window_title(title.as_ptr(), title.len()) }
    }
    pub fn title(&self) -> String {
        self.title.lock().unwrap().clone()
    }
    pub fn has_focus(&self) -> bool {
        unsafe { window_focused() }
    }
    pub fn is_minimized(&self) -> Option<bool> {
        Some(unsafe { window_hidden() })
    }
    pub fn is_visible(&self) -> Option<bool> {
        Some(unsafe { !window_hidden() })
    }
    pub fn fullscreen(&self) -> Option<Fullscreen> {
        unsafe { window_fullscreen().then_some(Fullscreen::Borderless(None)) }
    }
    pub fn set_fullscreen(&self, mode: Option<Fullscreen>) {
        unsafe { window_expand(mode.is_some()) }
    }
    pub fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), ExternalError> {
        if mode == CursorGrabMode::Confined {
            return unsupported();
        }
        unsafe { window_capture(mode == CursorGrabMode::Locked) }
        Ok(())
    }
    pub fn set_cursor_visible(&self, visible: bool) {
        unsafe { window_cursor_visible(visible) }
    }
    pub fn set_cursor(&self, cursor: Cursor) {
        if let Cursor::Icon(icon) = cursor {
            let s = icon.name();
            unsafe { window_cursor_icon(s.as_ptr(), s.len()) }
        }
    }
    // Browser tabs cannot be repositioned, decorated or focused by a worker.
    pub fn set_cursor_position(&self, _: Position) -> Result<(), ExternalError> {
        unsupported()
    }
    pub fn set_cursor_hittest(&self, _: bool) -> Result<(), ExternalError> {
        unsupported()
    }
    pub fn drag_window(&self) -> Result<(), ExternalError> {
        unsupported()
    }
    pub fn drag_resize_window(&self, _: ResizeDirection) -> Result<(), ExternalError> {
        unsupported()
    }
    pub fn theme(&self) -> Option<Theme> {
        None
    }
    pub fn is_decorated(&self) -> bool {
        false
    }
    pub fn is_maximized(&self) -> bool {
        false
    }
    pub fn is_resizable(&self) -> bool {
        true
    }
    pub fn enabled_buttons(&self) -> WindowButtons {
        WindowButtons::empty()
    }
    pub fn resize_increments(&self) -> Option<PhysicalSize<u32>> {
        None
    }
    pub fn set_min_inner_size(&self, _: Option<Size>) {}
    pub fn set_max_inner_size(&self, _: Option<Size>) {}
    pub fn set_resize_increments(&self, _: Option<Size>) {}
    pub fn set_ime_allowed(&self, _: bool) {}
    pub fn set_ime_purpose(&self, _: ImePurpose) {}
    pub fn set_ime_cursor_area(&self, _: Position, _: Size) {}
    pub fn set_outer_position(&self, _: Position) {}
    pub fn set_maximized(&self, _: bool) {}
    pub fn set_minimized(&self, _: bool) {}
    pub fn set_window_icon(&self, _: Option<Icon>) {}
    pub fn set_resizable(&self, _: bool) {}
    pub fn set_visible(&self, _: bool) {}
    pub fn set_decorations(&self, _: bool) {}
    pub fn set_theme(&self, _: Option<Theme>) {}
    pub fn set_transparent(&self, _: bool) {}
    pub fn set_blur(&self, _: bool) {}
    pub fn set_content_protected(&self, _: bool) {}
    pub fn set_window_level(&self, _: WindowLevel) {}
    pub fn set_enabled_buttons(&self, _: WindowButtons) {}
    pub fn request_user_attention(&self, _: Option<UserAttentionType>) {}
    pub fn show_window_menu(&self, _: Position) {}
    pub fn focus_window(&self) {}
    pub fn pre_present_notify(&self) {}
    pub fn reset_dead_keys(&self) {}
}
