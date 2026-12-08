//! Wayland `wlr-layer-shell` backend (`smithay-client-toolkit` + `wl_shm`).

use std::os::fd::{AsFd, AsRawFd, RawFd};

use anyhow::{Context, Result, anyhow};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface,
};
use smithay_client_toolkit::reexports::client::{Connection, EventQueue, QueueHandle};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use tiny_skia::Pixmap;

use crate::config::{Align, BarConfig, BarMode, Edge};
use crate::platform::{PlatformEvent, SurfaceKind};
use crate::ui::contract::{DrawerMode, LayoutMetrics, MouseButton, RectI32, ScrollAxis};
use crate::ui::input::KeyInput;
use crate::ui::layout::{DrawerLayout, MenuSurfaceLayout, StripLayout};
use crate::ui::render::pixmap_to_bgra;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// Map `(Edge, Align)` configuration to `wlr-layer-shell` [`Anchor`] flags.
#[must_use]
pub fn strip_anchor(edge: Edge, align: Align) -> Anchor {
    let v = match edge {
        Edge::Top => Anchor::TOP,
        Edge::Bottom => Anchor::BOTTOM,
    };
    let h = match align {
        Align::Left => Anchor::LEFT,
        Align::Right => Anchor::RIGHT,
    };
    v | h
}

struct WaylandState {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    modifiers: Modifiers,
    strip: Option<LayerSurface>,
    drawer: Option<LayerSurface>,
    tooltip: Option<LayerSurface>,
    menus: Vec<LayerSurface>,
    work_area: RectI32,
    toggle_rect: RectI32,
    strip_size: (u32, u32),
    events: Vec<PlatformEvent>,
}

impl WaylandState {
    fn surface_kind(&self, surface: &wl_surface::WlSurface) -> Option<SurfaceKind> {
        if self
            .strip
            .as_ref()
            .is_some_and(|l| l.wl_surface() == surface)
        {
            return Some(SurfaceKind::Strip);
        }
        if self
            .drawer
            .as_ref()
            .is_some_and(|l| l.wl_surface() == surface)
        {
            return Some(SurfaceKind::Drawer);
        }
        self.menus
            .iter()
            .position(|l| l.wl_surface() == surface)
            .map(SurfaceKind::Menu)
    }

    fn present_to_layer(&mut self, layer: &LayerSurface, pixmap: &Pixmap) -> Result<()> {
        let w = pixmap.width().cast_signed();
        let h = pixmap.height().cast_signed();
        let stride = w * 4;
        let bgra = pixmap_to_bgra(pixmap);
        let (buffer, canvas) = self
            .pool
            .create_buffer(w, h, stride, wl_shm::Format::Argb8888)
            .context("creating wl_shm buffer")?;
        canvas[..bgra.len()].copy_from_slice(&bgra);
        layer.wl_surface().damage_buffer(0, 0, w, h);
        buffer
            .attach_to(layer.wl_surface())
            .context("attaching wl_shm buffer to layer surface")?;
        layer.commit();
        Ok(())
    }
}

/// Active Wayland `wlr-layer-shell` backend.
pub struct WaylandPlatform {
    conn: Connection,
    event_queue: EventQueue<WaylandState>,
    state: WaylandState,
}

impl WaylandPlatform {
    /// Connect to Wayland and verify `zwlr_layer_shell_v1` support.
    ///
    /// # Errors
    /// Returns a clear diagnostic error if Wayland connection fails or `zwlr_layer_shell_v1` is absent.
    pub fn connect(bar: &BarConfig) -> Result<Self> {
        let conn = Connection::connect_to_env().context("connecting to Wayland display")?;
        let (globals, mut event_queue) =
            registry_queue_init::<WaylandState>(&conn).context("initializing Wayland registry")?;
        let qh = event_queue.handle();

        let compositor =
            CompositorState::bind(&globals, &qh).context("wl_compositor global not available")?;
        let layer_shell = LayerShell::bind(&globals, &qh).map_err(|_| {
            anyhow!(
                "Wayland compositor does not advertise zwlr_layer_shell_v1 \
                 (supported: Hyprland, Sway, River, Niri, KDE, Wayfire, LabWC)"
            )
        })?;
        let shm = Shm::bind(&globals, &qh).context("wl_shm global not available")?;
        let pool = SlotPool::new(512 * 512 * 4, &shm).context("allocating wl_shm slot pool")?;

        let mut state = WaylandState {
            registry_state: RegistryState::new(&globals),
            seat_state: SeatState::new(&globals, &qh),
            output_state: OutputState::new(&globals, &qh),
            compositor,
            layer_shell,
            shm,
            pool,
            keyboard: None,
            pointer: None,
            modifiers: Modifiers::default(),
            strip: None,
            drawer: None,
            tooltip: None,
            menus: Vec::new(),
            work_area: RectI32::new(0, 0, 1920, 1080),
            toggle_rect: RectI32::new(0, 0, 24, 24),
            strip_size: (28, bar.height),
            events: Vec::new(),
        };

        event_queue
            .roundtrip(&mut state)
            .context("initial Wayland roundtrip")?;
        refresh_output_bounds(&mut state, &bar.monitor);

        Ok(Self {
            conn,
            event_queue,
            state,
        })
    }

    #[must_use]
    pub fn raw_fd(&self) -> RawFd {
        self.conn.as_fd().as_raw_fd()
    }

    #[must_use]
    pub const fn work_area(&self) -> RectI32 {
        self.state.work_area
    }

    #[must_use]
    pub const fn toggle_global_rect(&self) -> RectI32 {
        self.state.toggle_rect
    }

    /// Dispatch queued Wayland events non-blockingly and return translated [`PlatformEvent`]s.
    ///
    /// # Errors
    /// Returns an error if the Wayland connection disconnects.
    pub fn drain_events(&mut self) -> Result<Vec<PlatformEvent>> {
        let _ = self.conn.flush();
        if let Some(guard) = self.event_queue.prepare_read() {
            let _ = guard.read();
        }
        self.event_queue
            .dispatch_pending(&mut self.state)
            .context("dispatching Wayland events")?;
        Ok(std::mem::take(&mut self.state.events))
    }

    /// Present Surface 1 (Tray Strip) as a `Layer::Top` layer-shell surface.
    ///
    /// # Errors
    /// Returns an error on Wayland buffer/flush failure.
    pub fn present_strip(
        &mut self,
        pixmap: &Pixmap,
        layout: &StripLayout,
        bar: &BarConfig,
    ) -> Result<()> {
        if bar.mode == BarMode::Button {
            self.state.strip = None;
            let _ = self.conn.flush();
            return Ok(());
        }

        let qh = self.event_queue.handle();
        let anchor = strip_anchor(bar.edge, bar.align);
        if self.state.strip.is_none() {
            let surface = self.state.compositor.create_surface(&qh);
            let layer = self.state.layer_shell.create_layer_surface(
                &qh,
                surface,
                Layer::Top,
                Some("better-trayer-strip"),
                None,
            );
            self.state.strip = Some(layer);
        }

        if let Some(layer) = self.state.strip.take() {
            layer.set_anchor(anchor);
            layer.set_size(layout.window_size.0, layout.window_size.1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            let top = if bar.edge == Edge::Top {
                bar.offset_y
            } else {
                0
            };
            let bottom = if bar.edge == Edge::Bottom {
                bar.offset_y
            } else {
                0
            };
            let left = if bar.align == Align::Left {
                bar.offset_x
            } else {
                0
            };
            let right = if bar.align == Align::Right {
                bar.offset_x
            } else {
                0
            };
            layer.set_margin(top, right, bottom, left);
            layer.set_exclusive_zone(if bar.strut {
                layout.window_size.1.cast_signed()
            } else {
                0
            });
            self.state.strip_size = layout.window_size;
            self.state.toggle_rect = layout.toggle_rect;
            self.state.present_to_layer(&layer, pixmap)?;
            self.state.strip = Some(layer);
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Present Surface 2 (Overflow Drawer) as a `Layer::Overlay` layer-shell surface.
    ///
    /// # Errors
    /// Returns an error on Wayland buffer/flush failure.
    pub fn present_drawer(
        &mut self,
        pixmap: &Pixmap,
        layout: &DrawerLayout,
        metrics: &LayoutMetrics,
    ) -> Result<()> {
        let qh = self.event_queue.handle();
        if self.state.drawer.is_none() {
            let surface = self.state.compositor.create_surface(&qh);
            let layer = self.state.layer_shell.create_layer_surface(
                &qh,
                surface,
                Layer::Overlay,
                Some("better-trayer-drawer"),
                None,
            );
            self.state.drawer = Some(layer);
        }

        if let Some(layer) = self.state.drawer.take() {
            let anchor = strip_anchor(metrics.bar_edge, Align::Right);
            layer.set_anchor(anchor);
            layer.set_size(layout.window_size.0, layout.window_size.1);
            let offset_edge = self.state.strip_size.1.cast_signed() + LayoutMetrics::ANCHOR_GAP;
            match metrics.bar_edge {
                Edge::Top => layer.set_margin(offset_edge, LayoutMetrics::MONITOR_MARGIN, 0, 0),
                Edge::Bottom => layer.set_margin(0, LayoutMetrics::MONITOR_MARGIN, offset_edge, 0),
            }
            let interactivity = match layout.mode {
                DrawerMode::Grid => KeyboardInteractivity::None,
                DrawerMode::Customize | DrawerMode::AddCustom => KeyboardInteractivity::OnDemand,
            };
            layer.set_keyboard_interactivity(interactivity);
            self.state.present_to_layer(&layer, pixmap)?;
            self.state.drawer = Some(layer);
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Close the drawer and tooltip layer surfaces.
    ///
    /// # Errors
    /// Returns an error on Wayland flush failure.
    pub fn hide_drawer(&mut self) -> Result<()> {
        self.state.drawer = None;
        self.state.tooltip = None;
        self.conn.flush()?;
        Ok(())
    }

    /// Present Surface 3 (SNI Context Menu chain).
    ///
    /// # Errors
    /// Returns an error on Wayland buffer/flush failure.
    pub fn present_menus(&mut self, surfaces: &[(Pixmap, MenuSurfaceLayout)]) -> Result<()> {
        let qh = self.event_queue.handle();
        self.state.menus.truncate(surfaces.len());
        while self.state.menus.len() < surfaces.len() {
            let surface = self.state.compositor.create_surface(&qh);
            let layer = self.state.layer_shell.create_layer_surface(
                &qh,
                surface,
                Layer::Overlay,
                Some("better-trayer-menu"),
                None,
            );
            self.state.menus.push(layer);
        }

        let layers = std::mem::take(&mut self.state.menus);
        for (layer, (pixmap, layout)) in layers.iter().zip(surfaces.iter()) {
            layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            layer.set_size(layout.window_size.0, layout.window_size.1);
            layer.set_margin(layout.global_pos.1.max(0), 0, 0, layout.global_pos.0.max(0));
            layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
            self.state.present_to_layer(layer, pixmap)?;
        }
        self.state.menus = layers;
        self.conn.flush()?;
        Ok(())
    }

    /// Close all open SNI menu surfaces.
    ///
    /// # Errors
    /// Returns an error on Wayland flush failure.
    pub fn hide_menus(&mut self) -> Result<()> {
        self.state.menus.clear();
        self.conn.flush()?;
        Ok(())
    }

    /// Present the delayed tooltip overlay.
    ///
    /// # Errors
    /// Returns an error on Wayland buffer/flush failure.
    pub fn present_tooltip(&mut self, pixmap: &Pixmap, global_pos: (i32, i32)) -> Result<()> {
        let qh = self.event_queue.handle();
        if self.state.tooltip.is_none() {
            let surface = self.state.compositor.create_surface(&qh);
            let layer = self.state.layer_shell.create_layer_surface(
                &qh,
                surface,
                Layer::Overlay,
                Some("better-trayer-tooltip"),
                None,
            );
            self.state.tooltip = Some(layer);
        }
        if let Some(layer) = self.state.tooltip.take() {
            layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            layer.set_size(pixmap.width(), pixmap.height());
            layer.set_margin(global_pos.1.max(0), 0, 0, global_pos.0.max(0));
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            self.state.present_to_layer(&layer, pixmap)?;
            self.state.tooltip = Some(layer);
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Hide the tooltip overlay.
    ///
    /// # Errors
    /// Returns an error on Wayland flush failure.
    pub fn hide_tooltip(&mut self) -> Result<()> {
        self.state.tooltip = None;
        self.conn.flush()?;
        Ok(())
    }

    /// Release all Wayland layer surfaces cleanly.
    ///
    /// # Errors
    /// Returns an error on Wayland flush failure.
    pub fn shutdown(&mut self) -> Result<()> {
        self.state.menus.clear();
        self.state.tooltip = None;
        self.state.drawer = None;
        self.state.strip = None;
        self.conn.flush()?;
        Ok(())
    }
}

fn refresh_output_bounds(state: &mut WaylandState, monitor: &str) {
    let mut first = None;
    for output in state.output_state.outputs() {
        if let Some(info) = state.output_state.info(&output)
            && let Some((w, h)) = info.logical_size
        {
            let (x, y) = info.logical_position.unwrap_or((0, 0));
            let rect = RectI32::new(x, y, w, h);
            if first.is_none() {
                first = Some(rect);
            }
            if info.name.as_deref() == Some(monitor) {
                state.work_area = rect;
                return;
            }
        }
    }
    if let Some(rect) = first {
        state.work_area = rect;
    }
}

impl CompositorHandler for WaylandState {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
        self.events.push(PlatformEvent::MonitorChanged);
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for WaylandState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.events.push(PlatformEvent::MonitorChanged);
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.events.push(PlatformEvent::MonitorChanged);
    }

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.events.push(PlatformEvent::MonitorChanged);
    }
}

impl LayerShellHandler for WaylandState {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self
            .drawer
            .as_ref()
            .is_some_and(|l| l.wl_surface() == layer.wl_surface())
        {
            self.drawer = None;
            self.events.push(PlatformEvent::FocusLost);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        _: LayerSurfaceConfigure,
        _: u32,
    ) {
        if let Some(kind) = self.surface_kind(layer.wl_surface()) {
            self.events.push(PlatformEvent::Expose(kind));
        }
    }
}

impl SeatHandler for WaylandState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard
            && let Some(kb) = self.keyboard.take()
        {
            kb.release();
        }
        if capability == Capability::Pointer
            && let Some(ptr) = self.pointer.take()
        {
            ptr.release();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for WaylandState {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if self
            .drawer
            .as_ref()
            .is_some_and(|l| l.wl_surface() == surface)
        {
            self.events.push(PlatformEvent::FocusLost);
        }
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if let Some(key) = translate_wayland_key(&event, self.modifiers) {
            self.events.push(PlatformEvent::Key(key));
        }
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if let Some(key) = translate_wayland_key(&event, self.modifiers) {
            self.events.push(PlatformEvent::Key(key));
        }
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for WaylandState {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let Some(surface) = self.surface_kind(&ev.surface) else {
                continue;
            };
            let x = ev.position.0.round() as i32;
            let y = ev.position.1.round() as i32;
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.events
                        .push(PlatformEvent::PointerMove { surface, x, y });
                }
                PointerEventKind::Leave { .. } => {
                    self.events.push(PlatformEvent::PointerLeave { surface });
                }
                PointerEventKind::Press { button, .. } => {
                    if let Some(btn) = map_linux_button(button) {
                        self.events.push(PlatformEvent::PointerButton {
                            surface,
                            x,
                            y,
                            global_x: x,
                            global_y: y,
                            button: btn,
                            pressed: true,
                        });
                    }
                }
                PointerEventKind::Release { button, .. } => {
                    if let Some(btn) = map_linux_button(button) {
                        self.events.push(PlatformEvent::PointerButton {
                            surface,
                            x,
                            y,
                            global_x: x,
                            global_y: y,
                            button: btn,
                            pressed: false,
                        });
                    }
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    if vertical.absolute.abs() > 0.1 || vertical.discrete != 0 {
                        let steps = if vertical.discrete != 0 {
                            vertical.discrete
                        } else if vertical.absolute > 0.0 {
                            1
                        } else {
                            -1
                        };
                        self.events.push(PlatformEvent::PointerScroll {
                            surface,
                            x,
                            y,
                            delta_steps: steps,
                            axis: ScrollAxis::Vertical,
                        });
                    } else if horizontal.absolute.abs() > 0.1 || horizontal.discrete != 0 {
                        let steps = if horizontal.discrete != 0 {
                            horizontal.discrete
                        } else if horizontal.absolute > 0.0 {
                            1
                        } else {
                            -1
                        };
                        self.events.push(PlatformEvent::PointerScroll {
                            surface,
                            x,
                            y,
                            delta_steps: steps,
                            axis: ScrollAxis::Horizontal,
                        });
                    }
                }
            }
        }
    }
}

impl ShmHandler for WaylandState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(WaylandState);
delegate_dispatch2!(WaylandState);

impl ProvidesRegistryState for WaylandState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

fn map_linux_button(code: u32) -> Option<MouseButton> {
    match code {
        BTN_LEFT => Some(MouseButton::Left),
        BTN_MIDDLE => Some(MouseButton::Middle),
        BTN_RIGHT => Some(MouseButton::Right),
        _ => None,
    }
}

fn translate_wayland_key(ev: &KeyEvent, modifiers: Modifiers) -> Option<KeyInput> {
    if modifiers.ctrl && (ev.keysym == Keysym::f || ev.keysym == Keysym::F) {
        return Some(KeyInput::CtrlF);
    }
    match ev.keysym {
        Keysym::Escape => Some(KeyInput::Escape),
        Keysym::Return | Keysym::KP_Enter => Some(KeyInput::Enter),
        Keysym::BackSpace => Some(KeyInput::Backspace),
        Keysym::Tab | Keysym::ISO_Left_Tab => Some(KeyInput::Tab {
            shift: modifiers.shift || ev.keysym == Keysym::ISO_Left_Tab,
        }),
        Keysym::Home => Some(KeyInput::Home),
        Keysym::End => Some(KeyInput::End),
        Keysym::Page_Up => Some(KeyInput::PageUp),
        Keysym::Page_Down => Some(KeyInput::PageDown),
        Keysym::Left => Some(KeyInput::ArrowLeft),
        Keysym::Right => Some(KeyInput::ArrowRight),
        Keysym::Up => Some(KeyInput::ArrowUp),
        Keysym::Down => Some(KeyInput::ArrowDown),
        Keysym::space => Some(KeyInput::Space),
        _ => ev
            .utf8
            .as_deref()
            .and_then(|s| s.chars().next())
            .filter(|c| !c.is_control())
            .map(KeyInput::Char),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_bar_edge_and_align_to_layer_anchors() {
        assert_eq!(
            strip_anchor(Edge::Top, Align::Right),
            Anchor::TOP | Anchor::RIGHT
        );
        assert_eq!(
            strip_anchor(Edge::Bottom, Align::Left),
            Anchor::BOTTOM | Anchor::LEFT
        );
    }
}
