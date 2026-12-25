//! Opt-in native Wayland window lifetime and trigger-relative placement.
//! Unsupported backends and xdg popups return false, allowing callers to use
//! their ordinary close/recreate fallback. No process-global window policy.
use crate::linux::wayland::window::{
    FrameLoop, PresentationState, WaylandSurfaceState, WaylandWindowStatePtr,
};
use gpui::{
    AnyWindowHandle, Bounds, DisplayId, Pixels, Point, Size, Window, WindowKind, WindowParams,
    WindowVisibility, layer_shell, point, px,
};
use std::cell::RefCell;
use wayland_client::{Proxy, protocol::wl_output};

thread_local! { static WINDOWS: RefCell<Vec<WaylandWindowStatePtr>> = const { RefCell::new(Vec::new()) }; }
#[derive(Default)]
pub(crate) struct State {
    enabled: bool,
    hidden: bool,
    reset_pending: bool,
    show_pending: bool,
    epoch: u64,
    preferred_scale: Option<f32>,
    layer: Option<layer_shell::LayerShellOptions>,
    target: Option<wl_output::WlOutput>,
    display_id: Option<DisplayId>,
    title: Option<String>,
    min_size: Option<Size<Pixels>>,
    app_id: Option<String>,
}
impl State {
    pub(crate) fn new(params: &WindowParams, target: Option<wl_output::WlOutput>) -> Self {
        Self {
            layer: match &params.kind {
                WindowKind::LayerShell(options) => Some(options.clone()),
                _ => None,
            },
            target,
            display_id: params.display_id,
            title: params
                .titlebar
                .as_ref()
                .and_then(|bar| bar.title.as_ref().map(ToString::to_string)),
            min_size: params.window_min_size,
            app_id: params.app_id.clone(),
            ..Self::default()
        }
    }
}
pub(crate) fn register(window: &WaylandWindowStatePtr, state: State) {
    window.state.borrow_mut().fast_native = state;
    WINDOWS.with_borrow_mut(|windows| windows.push(window.clone()));
}
pub(crate) fn unregister(window: &WaylandWindowStatePtr) {
    WINDOWS.with_borrow_mut(|windows| windows.retain(|entry| !entry.ptr_eq(window)));
}
fn lookup(handle: AnyWindowHandle) -> Option<WaylandWindowStatePtr> {
    WINDOWS.with_borrow(|windows| {
        windows
            .iter()
            .find(|entry| entry.handle() == handle)
            .cloned()
    })
}
pub(crate) fn hidden(window: &WaylandWindowStatePtr) -> bool {
    window.state.borrow().fast_native.hidden
}

/// An extension seam that leaves upstream GPUI's Window and PlatformWindow API intact.
pub trait NativeWindowExt {
    /// Enable retained unmap/remap for an ordinary or layer-shell Wayland window.
    /// Returns false on another backend or an xdg popup (whose grab cannot be reused).
    fn set_native_reusable(&mut self) -> bool;
    /// Unmap and release focus/input, or remap after a fresh configure handshake.
    /// Returns false if unsupported, not opted in, or still parenting native children.
    fn set_native_visible(&mut self, visible: bool) -> bool;
    /// Place a layer relative to a global logical trigger point on its current output.
    /// Output selection is made with WindowOptions::display_id when opening the window.
    fn position_native_popup(
        &mut self,
        trigger: Point<Pixels>,
        output: Bounds<Pixels>,
        inset: Pixels,
    ) -> bool;
}
impl NativeWindowExt for Window {
    fn set_native_reusable(&mut self) -> bool {
        let Some(window) = lookup(self.window_handle()) else {
            return false;
        };
        let mut state = window.state.borrow_mut();
        if matches!(state.surface_state, WaylandSurfaceState::Popup(_)) {
            return false;
        }
        state.fast_native.enabled = true;
        true
    }
    fn set_native_visible(&mut self, visible: bool) -> bool {
        let Some(window) = lookup(self.window_handle()) else {
            return false;
        };
        set_visible(&window, visible)
    }
    fn position_native_popup(
        &mut self,
        trigger: Point<Pixels>,
        output: Bounds<Pixels>,
        inset: Pixels,
    ) -> bool {
        let Some(window) = lookup(self.window_handle()) else {
            return false;
        };
        let mut state = window.state.borrow_mut();
        let origin = popup_origin(trigger, state.bounds.size, output, inset);
        let WaylandSurfaceState::LayerShell(layer) = &state.surface_state else {
            return false;
        };
        layer.layer_surface.set_anchor(wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor::Top | wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor::Left);
        let margin = (
            origin.y - output.origin.y,
            px(0.),
            px(0.),
            origin.x - output.origin.x,
        );
        layer.layer_surface.set_margin(
            f32::from(margin.0) as i32,
            0,
            0,
            f32::from(margin.3) as i32,
        );
        layer.layer_surface.set_exclusive_zone(-1);
        if let Some(options) = &mut state.fast_native.layer {
            options.anchor = layer_shell::Anchor::TOP | layer_shell::Anchor::LEFT;
            options.margin = Some(margin);
            options.exclusive_zone = Some(px(-1.));
        }
        if !state.fast_native.hidden {
            state.surface.commit();
        }
        true
    }
}
/// Constrain a native popup to one output, preferring below the trigger and
/// flipping above it when necessary. `inset` allows a transparent client shadow
/// to extend beyond the output without clipping the interactive content.
pub fn popup_origin(
    trigger: Point<Pixels>,
    size: Size<Pixels>,
    output: Bounds<Pixels>,
    inset: Pixels,
) -> Point<Pixels> {
    let min = output.origin - point(inset, inset);
    let max = output.bottom_right() - point(size.width, size.height) + point(inset, inset);
    let y = if trigger.y + size.height - inset <= output.bottom() {
        trigger.y - inset
    } else {
        trigger.y - size.height + inset
    };
    point(
        trigger.x.max(min.x).min(max.x.max(min.x)),
        y.max(min.y).min(max.y.max(min.y)),
    )
}
fn set_visible(window: &WaylandWindowStatePtr, visible: bool) -> bool {
    let mut state = window.state.borrow_mut();
    if !state.fast_native.enabled || !state.children.is_empty() {
        return false;
    }
    if !visible && state.fast_native.hidden {
        state.fast_native.show_pending = false;
        return true;
    }
    if visible && !state.fast_native.hidden {
        return true;
    }
    if visible && state.fast_native.reset_pending {
        state.fast_native.show_pending = true;
        return true;
    }
    if visible && let Some(target) = &state.fast_native.target {
        let client = state.client.get_client();
        if !client.borrow().wl_outputs.contains_key(&target.id()) {
            return false;
        }
    }
    state.fast_native.hidden = !visible;
    state.in_progress_configure = None;
    state.presentation = PresentationState::Unpresented;
    state.redraw_requested = true;
    state.pending_frame_callback.take();
    window.scheduled_frame_at.set(None);
    window.frame_loop.set(FrameLoop::Unconfigured);
    if !visible {
        // Null attachment is a real unmap, releasing compositor keyboard focus
        // and input regions while keeping the view, atlas, renderer and device.
        state.surface.attach(None, 0, 0);
        state.surface.commit();
        state.fast_native.epoch = state.fast_native.epoch.wrapping_add(1);
        state.fast_native.reset_pending = true;
        state.fast_native.preferred_scale = None;
        state.active = false;
        state.hovered = false;
        state.fast_native.show_pending = false;
        let connection = wayland_client::Connection::from_backend(
            state
                .surface
                .backend()
                .upgrade()
                .expect("live Wayland connection"),
        );
        connection.display().sync(
            &state.globals.qh,
            Reset {
                surface: state.surface.id(),
                epoch: state.fast_native.epoch,
            },
        );
        state.visibility = WindowVisibility::Hidden;
        let client = state.client.get_client();
        drop(state);
        {
            let mut client = client.borrow_mut();
            if client
                .mouse_focused_window
                .as_ref()
                .is_some_and(|entry| entry.ptr_eq(window))
            {
                client.mouse_focused_window = None;
                client.mouse_location = None;
                client.button_pressed = None;
            }
            if client
                .keyboard_focused_window
                .as_ref()
                .is_some_and(|entry| entry.ptr_eq(window))
            {
                client.keyboard_focused_window = None;
                client.repeat.current_id = client.repeat.current_id.wrapping_add(1);
                client.repeat.current_keycode = None;
                if let Some(input) = &client.text_input {
                    input.disable();
                    input.commit();
                }
                client.composing = false;
                client.ime_enabled = None;
                client.pre_edit_text = None;
                client.ime_pre_edit = None;
            }
        }
        notify(window, false);
    } else {
        // Unmapping resets role state. Restore it before the bufferless commit;
        // the configure reply, never an old frame callback, authorizes drawing.
        if let WaylandSurfaceState::LayerShell(layer) = &state.surface_state {
            let Some(options) = &state.fast_native.layer else {
                return false;
            };
            apply_layer(&layer.layer_surface, options, state.bounds.size);
        } else if let Some(toplevel) = state.surface_state.toplevel() {
            if let Some(title) = &state.fast_native.title {
                toplevel.set_title(title.clone());
            }
            if let Some(app_id) = &state.fast_native.app_id {
                toplevel.set_app_id(app_id.clone());
            }
            if let Some(size) = state.fast_native.min_size {
                toplevel.set_min_size(f32::from(size.width) as i32, f32::from(size.height) as i32);
            }
        }
        state.visibility = WindowVisibility::Visible;
        state.surface.commit();
        drop(state);
        notify(window, true);
    }
    true
}
fn apply_layer(
    layer: &wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    options: &layer_shell::LayerShellOptions,
    size: Size<Pixels>,
) {
    layer.set_size(f32::from(size.width) as u32, f32::from(size.height) as u32);
    layer.set_anchor(crate::linux::wayland::layer_shell::wayland_anchor(
        options.anchor,
    ));
    if layer.version() >= 2 {
        layer.set_layer(crate::linux::wayland::layer_shell::wayland_layer(
            options.layer,
        ));
    }
    layer.set_keyboard_interactivity(
        crate::linux::wayland::layer_shell::wayland_keyboard_interactivity(
            options.keyboard_interactivity,
        ),
    );
    layer.set_exclusive_zone(options.exclusive_zone.map(f32::from).unwrap_or(0.) as i32);
    if let Some(edge) = options.exclusive_edge
        && layer.version() >= 5
    {
        WaylandSurfaceState::apply_exclusive_edge(layer, options.anchor, edge);
    }
    if let Some((top, right, bottom, left)) = options.margin {
        layer.set_margin(
            f32::from(top) as i32,
            f32::from(right) as i32,
            f32::from(bottom) as i32,
            f32::from(left) as i32,
        );
    }
}
pub(crate) fn initial_scale(window: &WaylandWindowStatePtr) {
    let state = window.state.borrow();
    let client = state.client.get_client();
    let display_id = state.fast_native.display_id;
    drop(state);
    let client = client.borrow();
    let output = display_id
        .and_then(|display| {
            client
                .outputs
                .iter()
                .find(|(id, _)| u64::from(display) == id.protocol_id() as u64)
        })
        .or_else(|| {
            (client.outputs.len() == 1)
                .then(|| client.outputs.iter().next())
                .flatten()
        });
    let output = output.map(|(id, output)| {
        (
            id.clone(),
            output.clone(),
            client.fast_outputs.scale(id, output),
        )
    });
    drop(client);
    if let Some((id, output, output_scale)) = output {
        let mut state = window.state.borrow_mut();
        state.display = Some((id, output));
        let scale = state.fast_native.preferred_scale.unwrap_or(output_scale);
        if state.globals.fractional_scale_manager.is_none() {
            state.surface.set_buffer_scale(scale.ceil() as i32);
        }
        drop(state);
        window.rescale(scale);
    }
}
#[cfg(test)]
mod tests {
    use super::{PopupTarget, State, popup_origin, select_target};
    use gpui::{Bounds, point, px, size};
    #[test]
    fn shared_output_seams_belong_to_the_output_starting_at_the_seam() {
        fn target(id: u64, x: f32, y: f32) -> PopupTarget {
            PopupTarget {
                display_id: gpui::DisplayId::new(id),
                bounds: Bounds::new(point(px(x), px(y)), size(px(1920.), px(1080.))),
                name: None,
            }
        }
        let left = target(1, 0., 0.);
        let right = target(2, 1920., 0.);
        let bottom = target(3, 0., 1080.);
        assert_eq!(
            select_target(vec![left.clone(), right], Some(point(px(1920.), px(20.))))
                .unwrap()
                .display_id,
            gpui::DisplayId::new(2)
        );
        assert_eq!(
            select_target(vec![left, bottom], Some(point(px(20.), px(1080.))))
                .unwrap()
                .display_id,
            gpui::DisplayId::new(3)
        );
    }
    #[test]
    fn unmap_rejects_queued_configures_even_after_sync_until_remap() {
        let mut state = State::default();
        assert!(state.accepts_configure(0));
        state.hidden = true;
        state.reset_pending = true;
        state.epoch = 1;
        assert!(!state.accepts_configure(0));
        assert!(!state.accepts_configure(1));
        state.show_pending = true;
        assert!(!state.accepts_configure(1));
        state.reset_pending = false;
        assert!(!state.accepts_configure(1));
        state.hidden = false;
        assert!(state.accepts_configure(1));
        state.hidden = true;
        state.epoch = 2;
        assert!(!state.accepts_configure(1));
    }
    #[test]
    fn deferred_visibility_requires_both_epoch_and_current_visibility() {
        let mut state = State::default();
        assert!(state.current_visibility(0, true));
        state.hidden = true;
        state.epoch = 1;
        assert!(!state.current_visibility(0, true));
        assert!(state.current_visibility(1, false));
        state.hidden = false;
        assert!(!state.current_visibility(1, false));
        assert!(state.current_visibility(1, true));
        state.hidden = true;
        state.epoch = 2;
        assert!(!state.current_visibility(1, true));
    }
    #[test]
    fn trigger_placement_flips_and_constrains_on_negative_origin_output() {
        let output = Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1080.)));
        assert_eq!(
            popup_origin(
                point(px(-10.), px(1060.)),
                size(px(400.), px(300.)),
                output,
                px(20.)
            ),
            point(px(-380.), px(780.))
        );
        assert_eq!(
            popup_origin(
                point(px(-1910.), px(20.)),
                size(px(400.), px(300.)),
                output,
                px(20.)
            ),
            point(px(-1910.), px(0.))
        );
    }
    #[test]
    fn oversized_popup_stays_at_output_origin() {
        let output = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(100.)));
        assert_eq!(
            popup_origin(
                point(px(80.), px(80.)),
                size(px(200.), px(200.)),
                output,
                px(0.)
            ),
            output.origin
        );
    }
}

pub(crate) fn current_callback(
    window: &WaylandWindowStatePtr,
    callback: &wayland_client::protocol::wl_callback::WlCallback,
) -> bool {
    window.state.borrow().pending_frame_callback.as_ref() == Some(callback)
}

thread_local! {static CLIENT: RefCell<std::rc::Weak<RefCell<crate::linux::WaylandClientState>>> = const {RefCell::new(std::rc::Weak::new())};}
pub(crate) fn register_client(client: &std::rc::Rc<RefCell<crate::linux::WaylandClientState>>) {
    CLIENT.with_borrow_mut(|slot| *slot = std::rc::Rc::downgrade(client));
}
/// A snapshot of the output containing, or nearest to, a global logical trigger.
#[derive(Clone, Debug)]
pub struct PopupTarget {
    /// Pass to WindowOptions::display_id when creating a native surface.
    pub display_id: DisplayId,
    /// Global logical bounds, including fractional and mixed DPI placement.
    pub bounds: Bounds<Pixels>,
    /// Connector name, suitable for selecting the same output on a second connection.
    pub name: Option<String>,
}
/// Select an output from cached compositor metadata without a roundtrip.
/// With no coordinates, selection is deterministic and callers keep their own
/// preferred edge/margin policy. Returns None on another backend or before discovery.
pub fn popup_target(trigger: Option<Point<Pixels>>) -> Option<PopupTarget> {
    let client = CLIENT.with_borrow(|client| client.upgrade())?;
    let state = client.borrow();
    let mut targets = state
        .outputs
        .iter()
        .map(|(id, output)| PopupTarget {
            display_id: DisplayId::new(id.protocol_id() as u64),
            bounds: state.fast_outputs.bounds(id, output),
            name: output.name.clone(),
        })
        .collect::<Vec<_>>();
    targets.sort_by_key(|target| u64::from(target.display_id));
    select_target(targets, trigger)
}
fn select_target(targets: Vec<PopupTarget>, trigger: Option<Point<Pixels>>) -> Option<PopupTarget> {
    if let Some(trigger) = trigger {
        targets.into_iter().min_by(|a, b| {
            let a_contains = contains_trigger(a.bounds, trigger);
            let b_contains = contains_trigger(b.bounds, trigger);
            b_contains
                .cmp(&a_contains)
                .then_with(|| distance(trigger, a.bounds).total_cmp(&distance(trigger, b.bounds)))
        })
    } else {
        targets.into_iter().next()
    }
}
fn contains_trigger(bounds: Bounds<Pixels>, trigger: Point<Pixels>) -> bool {
    trigger.x >= bounds.left()
        && trigger.x < bounds.right()
        && trigger.y >= bounds.top()
        && trigger.y < bounds.bottom()
}

fn distance(point: Point<Pixels>, bounds: Bounds<Pixels>) -> f32 {
    let x = f32::from(point.x - point.x.max(bounds.left()).min(bounds.right()));
    let y = f32::from(point.y - point.y.max(bounds.top()).min(bounds.bottom()));
    x * x + y * y
}

fn notify(window: &WaylandWindowStatePtr, visible: bool) {
    // Extensions run inside Window::update. Defer callbacks until that borrow
    // ends, as GPUI's status callbacks update the same window themselves.
    let executor = window.state.borrow().globals.executor.clone();
    let epoch = window.state.borrow().fast_native.epoch;
    let window = window.clone();
    executor
        .spawn(async move {
            if !window
                .state
                .borrow()
                .fast_native
                .current_visibility(epoch, visible)
            {
                return;
            }
            if !visible {
                window.set_focused(false);
                window.set_hovered(false);
            }
            window.report_visibility(if visible {
                WindowVisibility::Visible
            } else {
                WindowVisibility::Hidden
            });
        })
        .detach();
}
struct Reset {
    surface: wayland_backend::client::ObjectId,
    epoch: u64,
}
impl wayland_client::Dispatch<wayland_client::protocol::wl_callback::WlCallback, Reset>
    for crate::linux::WaylandClientStatePtr
{
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_callback::WlCallback,
        _: wayland_client::protocol::wl_callback::Event,
        reset: &Reset,
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        let window = WINDOWS.with_borrow(|windows| {
            windows
                .iter()
                .find(|window| window.surface().id() == reset.surface)
                .cloned()
        });
        let Some(window) = window else { return };
        let mut state = window.state.borrow_mut();
        if state.fast_native.epoch != reset.epoch {
            return;
        }
        state.fast_native.reset_pending = false;
        let show = state.fast_native.show_pending;
        state.fast_native.show_pending = false;
        drop(state);
        if show {
            set_visible(&window, true);
        }
    }
}

impl State {
    fn accepts_configure(&self, epoch: u64) -> bool {
        self.epoch == epoch && !self.hidden && !self.reset_pending
    }
    fn current_visibility(&self, epoch: u64, visible: bool) -> bool {
        self.epoch == epoch && self.hidden == !visible
    }
}
pub(crate) fn configure_epoch(window: &WaylandWindowStatePtr) -> Option<u64> {
    let state = window.state.borrow();
    state
        .fast_native
        .accepts_configure(state.fast_native.epoch)
        .then_some(state.fast_native.epoch)
}
pub(crate) fn configure_current(window: &WaylandWindowStatePtr, epoch: u64) -> bool {
    window.state.borrow().fast_native.accepts_configure(epoch)
}
pub(crate) fn preferred_scale(state: &mut State, scale: f32) {
    if scale.is_finite() && scale > 0. {
        state.preferred_scale = Some(scale);
    }
}

pub(crate) fn set_title(window: &WaylandWindowStatePtr, title: &str) {
    let mut state = window.state.borrow_mut();
    state.fast_native.title = Some(title.to_owned());
    if let Some(toplevel) = state.surface_state.toplevel() {
        toplevel.set_title(title.to_owned());
    }
}
pub(crate) fn set_app_id(state: &mut State, app_id: &str) {
    state.app_id = Some(app_id.to_owned());
}
