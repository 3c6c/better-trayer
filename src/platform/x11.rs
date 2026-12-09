//! X11 platform backend (`x11rb`): dock strip, drawer popup, menu/tooltip popups, and `XEmbed` sync.

use std::os::fd::{AsRawFd, RawFd};

use anyhow::{Context, Result};
use tiny_skia::Pixmap;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::randr::{self, ConnectionExt as RandrExt};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask,
    Gcontext, ImageFormat, InputFocus, PropMode, StackMode, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as WrapperExt;

use crate::config::{Align, BarConfig, BarMode, Edge};
use crate::icons::RasterIcon;
use crate::model::AppKey;
use crate::platform::{PlatformEvent, SurfaceKind};
use crate::protocol::xembed::{TraySelectionMode, XEmbedHost};
use crate::ui::contract::{DrawerMode, LayoutMetrics, MouseButton, RectI32, ScrollAxis};
use crate::ui::input::KeyInput;
use crate::ui::layout::{DrawerLayout, MenuSurfaceLayout, StripLayout, anchor_drawer_to_toggle};
use crate::ui::render::pixmap_to_bgra;

#[derive(Debug, Clone, Copy)]
struct WmAtoms {
    window_type: Atom,
    window_type_dock: Atom,
    window_type_popup_menu: Atom,
    window_type_tooltip: Atom,
    window_opacity: Atom,
    state: Atom,
    state_sticky: Atom,
    state_skip_taskbar: Atom,
    state_skip_pager: Atom,
    state_above: Atom,
    strut_partial: Atom,
    class: Atom,
    normal_hints: Atom,
    size_hints: Atom,
}

impl WmAtoms {
    fn intern(conn: &RustConnection) -> Result<Self> {
        let intern =
            |name: &[u8]| -> Result<Atom> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        Ok(Self {
            window_type: intern(b"_NET_WM_WINDOW_TYPE")?,
            window_type_dock: intern(b"_NET_WM_WINDOW_TYPE_DOCK")?,
            window_type_popup_menu: intern(b"_NET_WM_WINDOW_TYPE_POPUP_MENU")?,
            window_type_tooltip: intern(b"_NET_WM_WINDOW_TYPE_TOOLTIP")?,
            window_opacity: intern(b"_NET_WM_WINDOW_OPACITY")?,
            state: intern(b"_NET_WM_STATE")?,
            state_sticky: intern(b"_NET_WM_STATE_STICKY")?,
            state_skip_taskbar: intern(b"_NET_WM_STATE_SKIP_TASKBAR")?,
            state_skip_pager: intern(b"_NET_WM_STATE_SKIP_PAGER")?,
            state_above: intern(b"_NET_WM_STATE_ABOVE")?,
            strut_partial: intern(b"_NET_WM_STRUT_PARTIAL")?,
            class: intern(b"WM_CLASS")?,
            normal_hints: intern(b"WM_NORMAL_HINTS")?,
            size_hints: intern(b"WM_SIZE_HINTS")?,
        })
    }
}

/// Active X11 display backend owning the tray selection, strip dock, and popup windows.
pub struct X11Platform {
    conn: RustConnection,
    screen_num: usize,
    root: Window,
    depth: u8,
    atoms: WmAtoms,
    xembed: XEmbedHost,
    strip_win: Window,
    strip_gc: Gcontext,
    strip_mapped: bool,
    strip_rect_global: RectI32,
    toggle_rect_global: RectI32,
    drawer_win: Window,
    drawer_gc: Gcontext,
    drawer_mapped: bool,
    drawer_rect_global: RectI32,
    tooltip_win: Window,
    tooltip_gc: Gcontext,
    tooltip_mapped: bool,
    menu_windows: Vec<(Window, Gcontext, RectI32)>,
    work_area: RectI32,
    monitor_name: String,
    key_mapping: Option<(u8, u8, Vec<u32>)>,
    pending: Vec<PlatformEvent>,
}

impl X11Platform {
    /// Connect to X11, claim `_NET_SYSTEM_TRAY_S<screen>`, create the Strip/Drawer windows, and
    /// adopt already-running `XEmbed` tray windows (e.g. icons docked into a previous bar tray).
    ///
    /// # Errors
    /// Returns an error if X11 connection, tray selection acquisition, or window creation fails.
    pub fn connect(bar: &BarConfig, selection_mode: TraySelectionMode) -> Result<Self> {
        let (conn, screen_num) =
            RustConnection::connect(None).context("connecting to X11 display")?;
        let root = conn.setup().roots[screen_num].root;
        let atoms = WmAtoms::intern(&conn)?;
        let mut xembed = XEmbedHost::acquire(&conn, screen_num, selection_mode)?;
        let argb = xembed.argb_visual();
        let depth = argb.map_or(conn.setup().roots[screen_num].root_depth, |(_, d, _)| d);

        let work_area = query_monitor_geometry(&conn, screen_num, &bar.monitor);

        // Subscribe to RandR screen change notifications if supported.
        let _ = randr::select_input(&conn, root, randr::NotifyMask::SCREEN_CHANGE);

        // Strip dock window (`trayer-srg` / XMonad.Util.Hacks compatible EWMH hints).
        let strip_win = create_surface_window(
            &conn,
            root,
            argb,
            false,
            EventMask::EXPOSURE
                | EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::POINTER_MOTION
                | EventMask::LEAVE_WINDOW
                | EventMask::STRUCTURE_NOTIFY
                | EventMask::SUBSTRUCTURE_NOTIFY,
        )?;
        let strip_gc = create_gc(&conn, strip_win)?;
        configure_strip_ewmh(&conn, strip_win, atoms)?;
        set_full_opacity(&conn, strip_win, atoms.window_opacity)?;

        // Drawer popup window (override-redirect so tiling WMs never tile it).
        let drawer_win = create_surface_window(
            &conn,
            root,
            argb,
            true,
            EventMask::EXPOSURE
                | EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::POINTER_MOTION
                | EventMask::LEAVE_WINDOW
                | EventMask::KEY_PRESS
                | EventMask::FOCUS_CHANGE
                | EventMask::SUBSTRUCTURE_NOTIFY,
        )?;
        let drawer_gc = create_gc(&conn, drawer_win)?;
        configure_popup_window(&conn, drawer_win, atoms, atoms.window_type_popup_menu)?;

        // Tooltip popup window.
        let tooltip_win = create_surface_window(&conn, root, argb, true, EventMask::EXPOSURE)?;
        let tooltip_gc = create_gc(&conn, tooltip_win)?;
        configure_popup_window(&conn, tooltip_win, atoms, atoms.window_type_tooltip)?;

        // Adopt already-docked XEmbed icons (apps only dock once, so they must be captured
        // from the previous tray owner's window tree or they stay hidden inside the old bar).
        let mut pending = Vec::new();
        match xembed.adopt_existing_xembed_windows(&conn) {
            Ok(adopted) => {
                for client in adopted {
                    pending.push(PlatformEvent::XEmbedDocked(client));
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to scan for existing XEmbed tray windows");
            }
        }

        let key_mapping = fetch_keyboard_mapping(&conn);
        conn.flush()?;

        Ok(Self {
            conn,
            screen_num,
            root,
            depth,
            atoms,
            xembed,
            strip_win,
            strip_gc,
            strip_mapped: false,
            strip_rect_global: RectI32::new(
                work_area.right() - 28,
                work_area.y,
                28,
                bar.height.cast_signed(),
            ),
            toggle_rect_global: RectI32::new(work_area.right() - 26, work_area.y + 1, 24, 24),
            drawer_win,
            drawer_gc,
            drawer_mapped: false,
            drawer_rect_global: RectI32::default(),
            tooltip_win,
            tooltip_gc,
            tooltip_mapped: false,
            menu_windows: Vec::new(),
            work_area,
            monitor_name: bar.monitor.clone(),
            key_mapping,
            pending,
        })
    }

    #[must_use]
    pub fn raw_fd(&self) -> RawFd {
        self.conn.stream().as_raw_fd()
    }

    #[must_use]
    pub const fn work_area(&self) -> RectI32 {
        self.work_area
    }

    #[must_use]
    pub const fn toggle_global_rect(&self) -> RectI32 {
        self.toggle_rect_global
    }

    #[must_use]
    pub fn snapshot_xembed_icon(&self, key: &AppKey) -> Option<RasterIcon> {
        let win = self.xembed.window_for_key(key)?;
        self.xembed.snapshot_icon_rgba(&self.conn, win)
    }

    /// Park a specific `XEmbed` window offscreen without destroying it.
    ///
    /// # Errors
    /// Returns an error on X11 connection failure.
    pub fn park_xembed(&mut self, key: &AppKey) -> Result<()> {
        if let Some(win) = self.xembed.window_for_key(key) {
            self.xembed.park_window(&self.conn, win)?;
            self.conn.flush()?;
        }
        Ok(())
    }

    /// Present Surface 1 (Tray Strip), updating EWMH `WM_NORMAL_HINTS` and visible `XEmbed` slots.
    ///
    /// # Errors
    /// Returns an error on X11 request failure.
    pub fn present_strip(
        &mut self,
        pixmap: &Pixmap,
        layout: &StripLayout,
        bar: &BarConfig,
    ) -> Result<()> {
        self.monitor_name.clone_from(&bar.monitor);
        if bar.mode == BarMode::Button {
            if self.strip_mapped {
                self.conn.unmap_window(self.strip_win)?;
                self.strip_mapped = false;
            }
            for slot in &layout.native_slots {
                if let Some(win) = self.xembed.window_for_key(&slot.key) {
                    self.xembed.park_window(&self.conn, win)?;
                }
            }
            self.conn.flush()?;
            return Ok(());
        }

        let w = layout.window_size.0.cast_signed();
        let h = layout.window_size.1.cast_signed();
        let x = match bar.align {
            Align::Left => self.work_area.x + bar.offset_x,
            Align::Right => self.work_area.right() - w - bar.offset_x,
        };
        let y = match bar.edge {
            Edge::Top => self.work_area.y + bar.offset_y,
            Edge::Bottom => self.work_area.bottom() - h - bar.offset_y,
        };
        self.strip_rect_global = RectI32::new(x, y, w, h);
        self.toggle_rect_global = RectI32::new(
            x + layout.toggle_rect.x,
            y + layout.toggle_rect.y,
            layout.toggle_rect.width,
            layout.toggle_rect.height,
        );

        self.conn.configure_window(
            self.strip_win,
            &ConfigureWindowAux::new()
                .x(x)
                .y(y)
                .width(layout.window_size.0)
                .height(layout.window_size.1)
                .stack_mode(StackMode::ABOVE),
        )?;
        // Update WM_NORMAL_HINTS min_width / min_height (exact trayer-srg contract for xmobar).
        update_wm_normal_hints(&self.conn, self.strip_win, self.atoms, layout.window_size)?;
        update_strut(
            &self.conn,
            self.strip_win,
            self.atoms,
            bar,
            self.strip_rect_global,
        )?;

        if !self.strip_mapped {
            self.conn.map_window(self.strip_win)?;
            self.strip_mapped = true;
        }

        present_pixmap(
            &self.conn,
            self.strip_win,
            self.strip_gc,
            self.depth,
            pixmap,
        )?;

        for slot in &layout.native_slots {
            if let Some(win) = self.xembed.window_for_key(&slot.key) {
                self.xembed.reparent_to_slot(
                    &self.conn,
                    win,
                    self.strip_win,
                    slot.rect,
                    slot.visible,
                )?;
            }
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Present Surface 2 (Overflow Drawer) anchored to toggle rect, parking children first in Customize.
    ///
    /// # Errors
    /// Returns an error on X11 request failure.
    pub fn present_drawer(
        &mut self,
        pixmap: &Pixmap,
        layout: &DrawerLayout,
        metrics: &LayoutMetrics,
    ) -> Result<()> {
        // Park any drawer XEmbed children marked invisible BEFORE painting Customize/AddCustom (`HANDOFF.md §0`).
        for slot in &layout.native_slots {
            if !slot.visible
                && let Some(win) = self.xembed.window_for_key(&slot.key)
            {
                self.xembed.park_window(&self.conn, win)?;
            }
        }

        let anchored = anchor_drawer_to_toggle(
            self.toggle_rect_global,
            layout.window_size,
            metrics.bar_edge,
            self.work_area,
            metrics,
        );
        self.drawer_rect_global = anchored;

        self.conn.configure_window(
            self.drawer_win,
            &ConfigureWindowAux::new()
                .x(anchored.x)
                .y(anchored.y)
                .width(layout.window_size.0)
                .height(layout.window_size.1)
                .stack_mode(StackMode::ABOVE),
        )?;
        if !self.drawer_mapped {
            self.conn.map_window(self.drawer_win)?;
            self.drawer_mapped = true;
        }
        if matches!(layout.mode, DrawerMode::Customize | DrawerMode::AddCustom) {
            let _ = self.conn.set_input_focus(
                InputFocus::POINTER_ROOT,
                self.drawer_win,
                x11rb::CURRENT_TIME,
            );
        }

        present_pixmap(
            &self.conn,
            self.drawer_win,
            self.drawer_gc,
            self.depth,
            pixmap,
        )?;

        // Restore visible drawer XEmbed slots only AFTER Grid geometry & paint are finalized.
        for slot in &layout.native_slots {
            if slot.visible
                && let Some(win) = self.xembed.window_for_key(&slot.key)
            {
                self.xembed
                    .reparent_to_slot(&self.conn, win, self.drawer_win, slot.rect, true)?;
            }
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Park drawer native children and unmap the drawer & tooltip.
    ///
    /// # Errors
    /// Returns an error on X11 failure.
    pub fn hide_drawer(&mut self) -> Result<()> {
        if self.drawer_mapped {
            let _ = self.conn.unmap_window(self.drawer_win);
            self.drawer_mapped = false;
        }
        self.hide_tooltip()?;
        self.conn.flush()?;
        Ok(())
    }

    /// Present Surface 3 (SNI Context Menu + submenu chain).
    ///
    /// # Errors
    /// Returns an error on X11 failure.
    pub fn present_menus(&mut self, surfaces: &[(Pixmap, MenuSurfaceLayout)]) -> Result<()> {
        while self.menu_windows.len() > surfaces.len() {
            if let Some((win, gc, _)) = self.menu_windows.pop() {
                let _ = self.conn.free_gc(gc);
                let _ = self.conn.destroy_window(win);
            }
        }
        let argb = self.xembed.argb_visual();
        while self.menu_windows.len() < surfaces.len() {
            let win = create_surface_window(
                &self.conn,
                self.root,
                argb,
                true,
                EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION
                    | EventMask::LEAVE_WINDOW
                    | EventMask::KEY_PRESS,
            )?;
            let gc = create_gc(&self.conn, win)?;
            configure_popup_window(
                &self.conn,
                win,
                self.atoms,
                self.atoms.window_type_popup_menu,
            )?;
            self.menu_windows.push((win, gc, RectI32::default()));
        }

        for (idx, (pixmap, layout)) in surfaces.iter().enumerate() {
            let (win, gc, rect_slot) = &mut self.menu_windows[idx];
            *rect_slot = RectI32::new(
                layout.global_pos.0,
                layout.global_pos.1,
                layout.window_size.0.cast_signed(),
                layout.window_size.1.cast_signed(),
            );
            self.conn.configure_window(
                *win,
                &ConfigureWindowAux::new()
                    .x(layout.global_pos.0)
                    .y(layout.global_pos.1)
                    .width(layout.window_size.0)
                    .height(layout.window_size.1)
                    .stack_mode(StackMode::ABOVE),
            )?;
            self.conn.map_window(*win)?;
            present_pixmap(&self.conn, *win, *gc, self.depth, pixmap)?;
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Destroy all open SNI menu windows.
    ///
    /// # Errors
    /// Returns an error on X11 failure.
    pub fn hide_menus(&mut self) -> Result<()> {
        for (win, gc, _) in self.menu_windows.drain(..) {
            let _ = self.conn.free_gc(gc);
            let _ = self.conn.destroy_window(win);
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Show or move the delayed tooltip popup.
    ///
    /// # Errors
    /// Returns an error on X11 failure.
    pub fn present_tooltip(&mut self, pixmap: &Pixmap, global_pos: (i32, i32)) -> Result<()> {
        self.conn.configure_window(
            self.tooltip_win,
            &ConfigureWindowAux::new()
                .x(global_pos.0)
                .y(global_pos.1)
                .width(pixmap.width())
                .height(pixmap.height())
                .stack_mode(StackMode::ABOVE),
        )?;
        if !self.tooltip_mapped {
            self.conn.map_window(self.tooltip_win)?;
            self.tooltip_mapped = true;
        }
        present_pixmap(
            &self.conn,
            self.tooltip_win,
            self.tooltip_gc,
            self.depth,
            pixmap,
        )?;
        self.conn.flush()?;
        Ok(())
    }

    /// Hide the tooltip popup.
    ///
    /// # Errors
    /// Returns an error on X11 failure.
    pub fn hide_tooltip(&mut self) -> Result<()> {
        if self.tooltip_mapped {
            let _ = self.conn.unmap_window(self.tooltip_win);
            self.tooltip_mapped = false;
            self.conn.flush()?;
        }
        Ok(())
    }

    /// Drain all pending X11 events into platform-agnostic [`PlatformEvent`] values.
    ///
    /// # Errors
    /// Returns an error if the X11 connection breaks.
    pub fn drain_events(&mut self) -> Result<Vec<PlatformEvent>> {
        let mut out = std::mem::take(&mut self.pending);
        while let Some(ev) = self.conn.poll_for_event()? {
            self.translate_event(&ev, &mut out)?;
        }
        Ok(out)
    }

    fn surface_for_window(&self, win: Window) -> Option<SurfaceKind> {
        if win == self.strip_win {
            return Some(SurfaceKind::Strip);
        }
        if win == self.drawer_win {
            return Some(SurfaceKind::Drawer);
        }
        self.menu_windows
            .iter()
            .position(|(w, _, _)| *w == win)
            .map(SurfaceKind::Menu)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single exhaustive X11 event translation match"
    )]
    fn translate_event(&mut self, ev: &Event, out: &mut Vec<PlatformEvent>) -> Result<()> {
        match ev {
            Event::ClientMessage(msg) => {
                if let Some(client) = self.xembed.handle_client_message(&self.conn, msg)? {
                    out.push(PlatformEvent::XEmbedDocked(client));
                }
            }
            Event::DestroyNotify(dn) => {
                if let Some(removed) = self.xembed.handle_destroy(dn.window) {
                    out.push(PlatformEvent::XEmbedDestroyed(removed.key));
                }
            }
            Event::SelectionClear(sc) => {
                if sc.selection == self.xembed.atoms().tray_selection {
                    // A racing client (e.g. a restarting bar's tray module) grabbed the selection.
                    // Try to take it straight back instead of exiting; only give up if it now
                    // genuinely belongs to someone else.
                    match self.xembed.reacquire(&self.conn) {
                        Ok(true) => {
                            tracing::warn!("tray selection was taken and re-acquired");
                            out.push(PlatformEvent::Expose(SurfaceKind::Strip));
                        }
                        Ok(false) => {
                            tracing::warn!("tray selection now owned by another client");
                            out.push(PlatformEvent::SelectionLost);
                        }
                        Err(err) => {
                            tracing::error!(error = %err, "failed to re-acquire tray selection");
                            out.push(PlatformEvent::SelectionLost);
                        }
                    }
                }
            }
            Event::Error(err) => {
                // BadWindow races with docked/destroyed foreign icons are routine; log quietly.
                tracing::debug!(error = ?err, "X11 protocol error");
            }
            Event::Expose(exp) if exp.count == 0 => {
                if let Some(surface) = self.surface_for_window(exp.window) {
                    out.push(PlatformEvent::Expose(surface));
                }
            }
            Event::MotionNotify(m) => {
                if let Some(surface) = self.surface_for_window(m.event) {
                    out.push(PlatformEvent::PointerMove {
                        surface,
                        x: i32::from(m.event_x),
                        y: i32::from(m.event_y),
                    });
                }
            }
            Event::LeaveNotify(l) => {
                if let Some(surface) = self.surface_for_window(l.event) {
                    out.push(PlatformEvent::PointerLeave { surface });
                }
            }
            Event::ButtonPress(bp) => {
                if let Some(surface) = self.surface_for_window(bp.event) {
                    match bp.detail {
                        1 => out.push(PlatformEvent::PointerButton {
                            surface,
                            x: i32::from(bp.event_x),
                            y: i32::from(bp.event_y),
                            global_x: i32::from(bp.root_x),
                            global_y: i32::from(bp.root_y),
                            button: MouseButton::Left,
                            pressed: true,
                        }),
                        2 => out.push(PlatformEvent::PointerButton {
                            surface,
                            x: i32::from(bp.event_x),
                            y: i32::from(bp.event_y),
                            global_x: i32::from(bp.root_x),
                            global_y: i32::from(bp.root_y),
                            button: MouseButton::Middle,
                            pressed: true,
                        }),
                        3 => out.push(PlatformEvent::PointerButton {
                            surface,
                            x: i32::from(bp.event_x),
                            y: i32::from(bp.event_y),
                            global_x: i32::from(bp.root_x),
                            global_y: i32::from(bp.root_y),
                            button: MouseButton::Right,
                            pressed: true,
                        }),
                        4 => out.push(PlatformEvent::PointerScroll {
                            surface,
                            x: i32::from(bp.event_x),
                            y: i32::from(bp.event_y),
                            delta_steps: -1,
                            axis: ScrollAxis::Vertical,
                        }),
                        5 => out.push(PlatformEvent::PointerScroll {
                            surface,
                            x: i32::from(bp.event_x),
                            y: i32::from(bp.event_y),
                            delta_steps: 1,
                            axis: ScrollAxis::Vertical,
                        }),
                        6 => out.push(PlatformEvent::PointerScroll {
                            surface,
                            x: i32::from(bp.event_x),
                            y: i32::from(bp.event_y),
                            delta_steps: -1,
                            axis: ScrollAxis::Horizontal,
                        }),
                        7 => out.push(PlatformEvent::PointerScroll {
                            surface,
                            x: i32::from(bp.event_x),
                            y: i32::from(bp.event_y),
                            delta_steps: 1,
                            axis: ScrollAxis::Horizontal,
                        }),
                        _ => {}
                    }
                }
            }
            Event::ButtonRelease(br) => {
                if let Some(surface) = self.surface_for_window(br.event) {
                    let button = match br.detail {
                        1 => Some(MouseButton::Left),
                        2 => Some(MouseButton::Middle),
                        3 => Some(MouseButton::Right),
                        _ => None,
                    };
                    if let Some(button) = button {
                        out.push(PlatformEvent::PointerButton {
                            surface,
                            x: i32::from(br.event_x),
                            y: i32::from(br.event_y),
                            global_x: i32::from(br.root_x),
                            global_y: i32::from(br.root_y),
                            button,
                            pressed: false,
                        });
                    }
                }
            }
            Event::KeyPress(kp) => {
                if let Some(key) =
                    decode_x11_key(kp.detail, u16::from(kp.state), self.key_mapping.as_ref())
                {
                    out.push(PlatformEvent::Key(key));
                }
            }
            Event::FocusOut(fo) if fo.event == self.drawer_win => {
                out.push(PlatformEvent::FocusLost);
            }
            Event::RandrScreenChangeNotify(_) => {
                self.work_area =
                    query_monitor_geometry(&self.conn, self.screen_num, &self.monitor_name);
                out.push(PlatformEvent::MonitorChanged);
            }
            _ => {}
        }
        Ok(())
    }

    /// Gracefully reparent all docked `XEmbed` icons back to root and destroy our windows.
    ///
    /// # Errors
    /// Returns an error if flushing fails.
    pub fn shutdown(&mut self) -> Result<()> {
        let _ = self.hide_menus();
        self.xembed.release_all_to_root(&self.conn)?;
        for (win, gc) in [
            (self.tooltip_win, self.tooltip_gc),
            (self.drawer_win, self.drawer_gc),
            (self.strip_win, self.strip_gc),
        ] {
            let _ = self.conn.free_gc(gc);
            let _ = self.conn.destroy_window(win);
        }
        self.conn.flush()?;
        Ok(())
    }
}

fn create_surface_window(
    conn: &RustConnection,
    root: Window,
    argb: Option<(u32, u8, u32)>,
    override_redirect: bool,
    mask: EventMask,
) -> Result<Window> {
    let win = conn.generate_id()?;
    let (depth, visual, mut aux) = if let Some((vis, d, cmap)) = argb {
        (
            d,
            vis,
            CreateWindowAux::new()
                .background_pixel(0)
                .border_pixel(0)
                .colormap(cmap)
                .event_mask(mask),
        )
    } else {
        (
            x11rb::COPY_DEPTH_FROM_PARENT,
            x11rb::COPY_FROM_PARENT,
            CreateWindowAux::new().event_mask(mask),
        )
    };
    if override_redirect {
        aux = aux.override_redirect(1);
    }
    conn.create_window(
        depth,
        win,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &aux,
    )?;
    Ok(win)
}

fn create_gc(conn: &RustConnection, drawable: Window) -> Result<Gcontext> {
    let gc = conn.generate_id()?;
    conn.create_gc(gc, drawable, &CreateGCAux::new())?;
    Ok(gc)
}

/// Tag a popup window with its EWMH type and force `_NET_WM_WINDOW_OPACITY` to 1.0 so compositors
/// (picom `inactive-opacity` / fading rules) never dim `override_redirect` popups into unreadability.
fn configure_popup_window(
    conn: &RustConnection,
    win: Window,
    atoms: WmAtoms,
    type_atom: Atom,
) -> Result<()> {
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.window_type,
        AtomEnum::ATOM,
        &[type_atom],
    )?;
    set_full_opacity(conn, win, atoms.window_opacity)
}

fn set_full_opacity(conn: &RustConnection, win: Window, opacity_atom: Atom) -> Result<()> {
    // X11 fixed-point opacity: 0xFFFFFFFF == fully opaque.
    conn.change_property32(
        PropMode::REPLACE,
        win,
        opacity_atom,
        AtomEnum::CARDINAL,
        &[0xFFFF_FFFF],
    )?;
    Ok(())
}

fn configure_strip_ewmh(conn: &RustConnection, win: Window, atoms: WmAtoms) -> Result<()> {
    conn.change_property8(
        PropMode::REPLACE,
        win,
        atoms.class,
        AtomEnum::STRING,
        b"better-trayer\0BetterTrayer\0",
    )?;
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.window_type,
        AtomEnum::ATOM,
        &[atoms.window_type_dock],
    )?;
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.state,
        AtomEnum::ATOM,
        &[
            atoms.state_sticky,
            atoms.state_skip_taskbar,
            atoms.state_skip_pager,
            atoms.state_above,
        ],
    )?;
    Ok(())
}

fn update_wm_normal_hints(
    conn: &RustConnection,
    win: Window,
    atoms: WmAtoms,
    size: (u32, u32),
) -> Result<()> {
    // ICCCM WM_SIZE_HINTS (18 u32s): flags = PMinSize (1<<4) | PMaxSize (1<<5).
    let mut hints = [0u32; 18];
    hints[0] = (1 << 4) | (1 << 5);
    hints[5] = size.0; // min_width
    hints[6] = size.1; // min_height
    hints[7] = size.0; // max_width
    hints[8] = size.1; // max_height
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.normal_hints,
        atoms.size_hints,
        &hints,
    )?;
    Ok(())
}

fn update_strut(
    conn: &RustConnection,
    win: Window,
    atoms: WmAtoms,
    bar: &BarConfig,
    rect: RectI32,
) -> Result<()> {
    if !bar.strut {
        let _ = conn.delete_property(win, atoms.strut_partial);
        return Ok(());
    }
    let mut strut = [0u32; 12];
    let x0 = rect.x.max(0) as u32;
    let x1 = (rect.right() - 1).max(0) as u32;
    match bar.edge {
        Edge::Top => {
            strut[2] = rect.bottom().max(0) as u32;
            strut[8] = x0;
            strut[9] = x1;
        }
        Edge::Bottom => {
            strut[3] = rect.height.max(0) as u32;
            strut[10] = x0;
            strut[11] = x1;
        }
    }
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.strut_partial,
        AtomEnum::CARDINAL,
        &strut,
    )?;
    Ok(())
}

/// Maximum image bytes per `PutImage` request. The X11 protocol caps any single request at
/// 262,140 bytes (65535 * 4 minus header), so large surfaces (Customize is 360x420 = ~605 KB)
/// must be split into row bands or the paint silently fails and the window stays transparent.
const MAX_PUT_IMAGE_BYTES: usize = 240 * 1024;

/// Present a CPU-rendered pixmap onto `win` via `PutImage`, splitting into row bands that each
/// stay under the X11 maximum request size.
///
/// # Errors
/// Returns an error on X11 request failure.
pub fn present_pixmap(
    conn: &RustConnection,
    win: Window,
    gc: Gcontext,
    depth: u8,
    pixmap: &Pixmap,
) -> Result<()> {
    let bgra = pixmap_to_bgra(pixmap);
    let width = u16::try_from(pixmap.width()).unwrap_or(1);
    let height = u16::try_from(pixmap.height()).unwrap_or(1);
    let stride = pixmap.width() as usize * 4;
    if stride == 0 {
        return Ok(());
    }
    let rows_per_chunk = (MAX_PUT_IMAGE_BYTES / stride).clamp(1, u16::MAX as usize) as u16;
    let mut y: u16 = 0;
    while y < height {
        let rows = rows_per_chunk.min(height - y);
        let start = y as usize * stride;
        let end = start + rows as usize * stride;
        conn.put_image(
            ImageFormat::Z_PIXMAP,
            win,
            gc,
            width,
            rows,
            0,
            i16::try_from(y).unwrap_or(i16::MAX),
            0,
            depth,
            &bgra[start..end],
        )?;
        y += rows;
    }
    Ok(())
}

fn query_monitor_geometry(conn: &RustConnection, screen_num: usize, monitor: &str) -> RectI32 {
    let screen = &conn.setup().roots[screen_num];
    let fallback = RectI32::new(
        0,
        0,
        i32::from(screen.width_in_pixels),
        i32::from(screen.height_in_pixels),
    );
    let Ok(res_cookie) = conn.randr_get_screen_resources_current(screen.root) else {
        return fallback;
    };
    let Ok(res) = res_cookie.reply() else {
        return fallback;
    };
    let primary = conn
        .randr_get_output_primary(screen.root)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.output);

    let mut first_active = None;
    for &output in &res.outputs {
        let Ok(info_cookie) = conn.randr_get_output_info(output, res.config_timestamp) else {
            continue;
        };
        let Ok(info) = info_cookie.reply() else {
            continue;
        };
        if info.crtc == 0 {
            continue;
        }
        let Ok(crtc_cookie) = conn.randr_get_crtc_info(info.crtc, res.config_timestamp) else {
            continue;
        };
        let Ok(crtc) = crtc_cookie.reply() else {
            continue;
        };
        let rect = RectI32::new(
            i32::from(crtc.x),
            i32::from(crtc.y),
            i32::from(crtc.width),
            i32::from(crtc.height),
        );
        if first_active.is_none() {
            first_active = Some(rect);
        }
        let name = String::from_utf8_lossy(&info.name);
        if (monitor.eq_ignore_ascii_case("primary") && primary == Some(output)) || name == monitor {
            return rect;
        }
    }
    first_active.unwrap_or(fallback)
}

fn fetch_keyboard_mapping(conn: &RustConnection) -> Option<(u8, u8, Vec<u32>)> {
    let min_kc = conn.setup().min_keycode;
    let max_kc = conn.setup().max_keycode;
    let count = max_kc.checked_sub(min_kc)?.checked_add(1)?;
    let reply = conn
        .get_keyboard_mapping(min_kc, count)
        .ok()?
        .reply()
        .ok()?;
    Some((min_kc, reply.keysyms_per_keycode, reply.keysyms))
}

fn decode_x11_key(
    keycode: u8,
    state_mask: u16,
    mapping: Option<&(u8, u8, Vec<u32>)>,
) -> Option<KeyInput> {
    let (min_kc, per_kc, keysyms) = mapping?;
    if keycode < *min_kc || *per_kc == 0 {
        return None;
    }
    let shift = (state_mask & 1) != 0;
    let ctrl = (state_mask & 4) != 0;
    let base = usize::from(keycode - *min_kc) * usize::from(*per_kc);
    let col = usize::from(shift && *per_kc > 1);
    let sym = *keysyms.get(base + col).or_else(|| keysyms.get(base))?;
    if sym == 0 {
        return None;
    }
    if ctrl && (sym == 0x0066 || sym == 0x0046) {
        return Some(KeyInput::CtrlF);
    }
    match sym {
        0xff1b => Some(KeyInput::Escape),
        0xff0d | 0xff8d => Some(KeyInput::Enter),
        0xff08 => Some(KeyInput::Backspace),
        0xff09 | 0xfe20 => Some(KeyInput::Tab {
            shift: shift || sym == 0xfe20,
        }),
        0xff50 => Some(KeyInput::Home),
        0xff57 => Some(KeyInput::End),
        0xff55 => Some(KeyInput::PageUp),
        0xff56 => Some(KeyInput::PageDown),
        0xff51 => Some(KeyInput::ArrowLeft),
        0xff52 => Some(KeyInput::ArrowUp),
        0xff53 => Some(KeyInput::ArrowRight),
        0xff54 => Some(KeyInput::ArrowDown),
        0x0020 => Some(KeyInput::Space),
        0x0021..=0x007e => char::from_u32(sym).map(KeyInput::Char),
        _ => None,
    }
}
