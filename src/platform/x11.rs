//! X11 platform backend (`x11rb`): dock strip, drawer popup, menu/tooltip popups, and `XEmbed` sync.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, RawFd};

use anyhow::{Context, Result};
use tiny_skia::Pixmap;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::randr::{self, ConnectionExt as RandrExt};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt, CreateGCAux,
    CreateWindowAux, EventMask, Gcontext, GrabMode, GrabStatus, ImageFormat, InputFocus, ModMask,
    NotifyDetail, NotifyMode, PropMode, StackMode, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as WrapperExt;

use crate::config::{Align, BarConfig, BarMode, Edge};
use crate::icons::RasterIcon;
use crate::model::AppKey;
use crate::platform::{PlatformEvent, SurfaceKind};
use crate::protocol::xembed::{
    DockedXEmbedClient, TrayAtoms, TrayClient, TraySelectionMode, XEmbedHost, find_argb_visual,
    resolve_window_identity, snapshot_window_rgba,
};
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

/// Mapped flags for our windows plus pointer-grab state while menus are open.
#[derive(Debug, Default)]
struct SurfacedState {
    mapped: MappedWindows,
    /// Pointer grabbed while a context menu is open (outside click = dismissal).
    pointer_grabbed: bool,
}

/// Mapped flags for our popup/dock windows.
#[derive(Debug, Default)]
struct MappedWindows {
    strip: bool,
    drawer: bool,
    tooltip: bool,
}

/// Active X11 display backend owning the tray selection, strip dock, and popup windows.
pub struct X11Platform {
    conn: RustConnection,
    screen_num: usize,
    root: Window,
    depth: u8,
    atoms: WmAtoms,
    /// Tray host state; `None` when running in embedded single-icon client mode.
    xembed: Option<XEmbedHost>,
    /// Embedded client state; `Some` when docked into an external tray (e.g. `Polybar`'s tray).
    embedded: Option<TrayClient>,
    /// Live `XEmbed` icons currently hosted by the external tray (embedded mode remote entries).
    external: HashMap<AppKey, Window>,
    /// Atoms of the tray selection (embedded mode scans need them without a host).
    tray_atoms: Option<TrayAtoms>,
    /// Icon-window GC in embedded mode.
    embedded_gc: Option<Gcontext>,
    strip_win: Window,
    strip_gc: Gcontext,
    /// The bar window the strip is stacked directly above (host mode), if one was found.
    bar_win: Option<Window>,
    strip_rect_global: RectI32,
    toggle_rect_global: RectI32,
    drawer_win: Window,
    drawer_gc: Gcontext,
    drawer_rect_global: RectI32,
    tooltip_win: Window,
    tooltip_gc: Gcontext,
    menu_windows: Vec<(Window, Gcontext, RectI32)>,
    /// Per-surface mapped flags and pointer-grab state.
    surfaced: SurfacedState,
    work_area: RectI32,
    monitor_name: String,
    key_mapping: Option<(u8, u8, Vec<u32>)>,
    pending: Vec<PlatformEvent>,
}

impl X11Platform {
    /// Stack the strip right above the bar, not the whole stack, so fullscreen windows still
    /// cover it; with no bar found it goes on top like any standalone tray.
    fn restack_strip(&mut self) -> Result<()> {
        self.bar_win = self.bar_window_under(self.strip_rect_global);
        let mut aux = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
        if let Some(bar_win) = self.bar_win {
            aux = aux.sibling(bar_win);
        }
        self.conn.configure_window(self.strip_win, &aux)?;
        self.conn.flush()?;
        Ok(())
    }

    /// The other dock window (the bar) overlapping `rect`, if any.
    fn bar_window_under(&self, rect: RectI32) -> Option<Window> {
        // A reparenting WM framed us: a root-level sibling would be a BadMatch; let the WM stack us.
        let parent = self
            .conn
            .query_tree(self.strip_win)
            .ok()?
            .reply()
            .ok()?
            .parent;
        if parent != self.root {
            return None;
        }
        let tree = self.conn.query_tree(self.root).ok()?.reply().ok()?;
        tree.children.into_iter().rev().find(|&win| {
            win != self.strip_win
                && self
                    .conn
                    .get_property(false, win, self.atoms.window_type, AtomEnum::ATOM, 0, 8)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .and_then(|r| {
                        r.value32()
                            .map(|mut v| v.any(|a| a == self.atoms.window_type_dock))
                    })
                    .unwrap_or(false)
                && self
                    .conn
                    .get_geometry(win)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|g| {
                        rect.intersects(RectI32::new(
                            i32::from(g.x),
                            i32::from(g.y),
                            i32::from(g.width),
                            i32::from(g.height),
                        ))
                    })
        })
    }

    /// Check (on a short-lived connection) whether another client currently owns the system tray.
    ///
    /// # Errors
    /// Returns an error if the X11 connection cannot be established.
    pub fn tray_owned() -> Result<bool> {
        let (conn, screen_num) =
            RustConnection::connect(None).context("connecting to X11 display")?;
        let atoms = TrayAtoms::intern(&conn, screen_num)?;
        let owner = conn
            .get_selection_owner(atoms.tray_selection)?
            .reply()?
            .owner;
        Ok(owner != x11rb::NONE)
    }

    /// Connect to X11 in **embedded client mode**: dock a single toggle icon into the already
    /// running tray owner (e.g. Polybar's tray module), exactly like any other tray app.
    ///
    /// No strip window is created, no tray selection is claimed, and `XEmbed` apps (`copyq`,
    /// `ktts`, `nm-applet`, ...) stay in the bar's own tray untouched.
    ///
    /// # Errors
    /// Returns an error if X11 connection or docking fails (e.g. no tray owner running).
    pub fn connect_embedded(bar: &BarConfig) -> Result<Self> {
        let (conn, screen_num) =
            RustConnection::connect(None).context("connecting to X11 display")?;
        let root = conn.setup().roots[screen_num].root;
        let atoms = WmAtoms::intern(&conn)?;
        let argb = find_argb_visual(&conn, screen_num)?;
        let depth = argb.map_or(conn.setup().roots[screen_num].root_depth, |(_, d, _)| d);

        let work_area = query_monitor_geometry(&conn, screen_num, &bar.monitor);
        let _ = randr::select_input(&conn, root, randr::NotifyMask::SCREEN_CHANGE);
        select_raw_button_presses(&conn, root);

        let tray_atoms = TrayAtoms::intern(&conn, screen_num).ok();
        let client = TrayClient::dock(&conn, screen_num, root, argb)
            .context("docking better-trayer icon into the running tray")?;
        let icon_win = client.window;
        let embedded_gc = create_gc(&conn, icon_win)?;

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

        let tooltip_win = create_surface_window(&conn, root, argb, true, EventMask::EXPOSURE)?;
        let tooltip_gc = create_gc(&conn, tooltip_win)?;
        configure_popup_window(&conn, tooltip_win, atoms, atoms.window_type_tooltip)?;

        let key_mapping = fetch_keyboard_mapping(&conn);
        conn.flush()?;

        let mut platform = Self {
            conn,
            screen_num,
            root,
            depth,
            atoms,
            xembed: None,
            embedded: Some(client),
            external: HashMap::new(),
            tray_atoms,
            surfaced: SurfacedState::default(),
            embedded_gc: Some(embedded_gc),
            strip_win: x11rb::NONE,
            strip_gc: 0,
            bar_win: None,
            strip_rect_global: RectI32::default(),
            toggle_rect_global: RectI32::new(work_area.right() - 24, work_area.y, 24, 24),
            drawer_win,
            drawer_gc,
            drawer_rect_global: RectI32::default(),
            tooltip_win,
            tooltip_gc,
            menu_windows: Vec::new(),
            work_area,
            monitor_name: bar.monitor.clone(),
            key_mapping,
            pending: Vec::new(),
        };
        platform.refresh_embedded_anchor();
        Ok(platform)
    }

    /// Query the embedded icon window's current size (defaulting to 24 when unknown).
    #[must_use]
    pub fn embedded_icon_size(&self) -> i32 {
        if let Some(tc) = &self.embedded
            && let Ok(reply) = self.conn.get_geometry(tc.window)
            && let Ok(geom) = reply.reply()
            && geom.width > 0
        {
            return i32::from(geom.width).clamp(12, 96);
        }
        24
    }

    /// Re-read the embedded icon's global position so the drawer anchors to it.
    fn refresh_embedded_anchor(&mut self) {
        let Some(tc) = self.embedded else {
            return;
        };
        let Ok(geom_reply) = self.conn.get_geometry(tc.window) else {
            return;
        };
        let Ok(geom) = geom_reply.reply() else {
            return;
        };
        let Ok(coords_reply) = self.conn.translate_coordinates(tc.window, self.root, 0, 0) else {
            return;
        };
        let Ok(coords) = coords_reply.reply() else {
            return;
        };
        self.toggle_rect_global = RectI32::new(
            i32::from(coords.dst_x),
            i32::from(coords.dst_y),
            i32::from(geom.width),
            i32::from(geom.height),
        );
    }

    /// Connect to X11 in **host mode**: claim `_NET_SYSTEM_TRAY_S<screen>` (replacing any previous
    /// owner when requested), create the Strip/Drawer windows, and adopt already-running `XEmbed`
    /// tray windows (e.g. icons docked into a previous bar tray).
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
        select_raw_button_presses(&conn, root);
        // Top-level map/stack changes, so the strip can follow the bar's stacking.
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
        )?;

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
            xembed: Some(xembed),
            embedded: None,
            external: HashMap::new(),
            tray_atoms: None,
            embedded_gc: None,
            strip_win,
            strip_gc,
            bar_win: None,
            surfaced: SurfacedState::default(),
            strip_rect_global: RectI32::new(
                work_area.right() - 28,
                work_area.y,
                28,
                bar.height.cast_signed(),
            ),
            toggle_rect_global: RectI32::new(work_area.right() - 26, work_area.y + 1, 24, 24),
            drawer_win,
            drawer_gc,
            drawer_rect_global: RectI32::default(),
            tooltip_win,
            tooltip_gc,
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
    pub fn is_embedded_icon(&self) -> bool {
        self.embedded.is_some()
    }

    #[must_use]
    pub fn snapshot_xembed_icon(&self, key: &AppKey) -> Option<RasterIcon> {
        let win = self.xembed.as_ref()?.window_for_key(key)?;
        self.xembed.as_ref()?.snapshot_icon_rgba(&self.conn, win)
    }

    /// Scan the external tray owner's window tree for live `XEmbed` icons (embedded mode).
    ///
    /// Returns the resolved identity of every icon currently hosted by the external tray
    /// (e.g. `ktts` docked into Polybar). Also refreshes the cached window per [`AppKey`].
    ///
    /// # Errors
    /// Returns an error if flushing the X11 connection fails.
    pub fn scan_external_xembed(&mut self) -> Result<Vec<DockedXEmbedClient>> {
        let Some(atoms) = self.tray_atoms else {
            return Ok(Vec::new());
        };
        let Some(owner) = self
            .conn
            .get_selection_owner(atoms.tray_selection)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| reply.owner)
            .filter(|&owner| owner != x11rb::NONE)
        else {
            self.external.clear();
            return Ok(Vec::new());
        };

        // Walk ONLY the tray owner's subtree: the desktop-wide tree can contain hundreds of
        // unrelated windows (Electron apps, docks) that would exhaust the scan budget before
        // ever reaching the tray slots.
        let mut found = Vec::new();
        let mut frontier = vec![(owner, 0usize)];
        let mut scanned = 0usize;
        let mut windows: HashMap<AppKey, Window> = HashMap::new();

        while let Some((win, depth)) = frontier.pop() {
            scanned += 1;
            if scanned > 512 {
                break;
            }
            // Skip our own embedded icon: it carries `_XEMBED_INFO` but is not an app.
            if self.embedded.as_ref().is_some_and(|tc| win == tc.window) {
                continue;
            }

            let has_xembed_info = self
                .conn
                .get_property(false, win, atoms.xembed_info, AtomEnum::ANY, 0, 2)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|reply| !reply.value.is_empty());

            if has_xembed_info {
                let client = resolve_window_identity(&self.conn, win, atoms);
                windows.insert(client.key.clone(), win);
                found.push(client);
                continue;
            }

            if depth < 5
                && let Ok(children) = self
                    .conn
                    .query_tree(win)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .map(|reply| reply.children)
                    .ok_or_else(|| anyhow::anyhow!("query_tree"))
            {
                for child in children {
                    frontier.push((child, depth + 1));
                }
            }
        }

        self.external = windows;
        self.conn.flush()?;
        Ok(found)
    }

    /// Best-effort pixel capture of an external tray icon (embedded mode drawer entries).
    #[must_use]
    pub fn snapshot_external_icon(&self, key: &AppKey) -> Option<RasterIcon> {
        let win = self.external.get(key)?;
        snapshot_window_rgba(&self.conn, *win)
    }

    /// Forward a click to a live external tray icon via `XTest` at its real position, so the
    /// application opens its own popup exactly as if the user had clicked its tray icon.
    ///
    /// # Errors
    /// Returns an error when the icon is unknown or the X11 request fails.
    pub fn click_external_xembed(&mut self, key: &AppKey) -> Result<()> {
        tracing::debug!(%key, "forwarding click to external tray icon");
        let Some(&win) = self.external.get(key) else {
            anyhow::bail!("no live external icon for {key}");
        };
        let geom = self
            .conn
            .get_geometry(win)?
            .reply()
            .context("reading external icon geometry")?;
        let coords = self
            .conn
            .translate_coordinates(
                win,
                self.root,
                i16::try_from(geom.width / 2).unwrap_or(0),
                i16::try_from(geom.height / 2).unwrap_or(0),
            )?
            .reply()
            .context("translating external icon position")?;
        // `translate_coordinates` was given the icon-center point, so dst is already the center.
        let x = i32::from(coords.dst_x);
        let y = i32::from(coords.dst_y);
        let (x, y) = (
            i16::try_from(x).unwrap_or(i16::MAX),
            i16::try_from(y).unwrap_or(i16::MAX),
        );

        // Mirror a real user click exactly like `xdotool` does: warp the real pointer to the
        // icon position (generating the enter/motion events toolkits expect), then press and
        // release button 1 via XTest at the current pointer position.
        // dest_window = root makes (x, y) absolute screen coordinates; src = NONE skips the
        // source rectangle so no relative offset logic applies.
        self.conn
            .warp_pointer(x11rb::NONE, self.root, 0, 0, 0, 0, x, y)
            .context("warping pointer to external tray icon")?;
        self.conn.flush()?;
        x11rb::protocol::xtest::fake_input(
            &self.conn,
            x11rb::protocol::xproto::BUTTON_PRESS_EVENT,
            1,
            0,
            self.root,
            0,
            0,
            0,
        )?;
        x11rb::protocol::xtest::fake_input(
            &self.conn,
            x11rb::protocol::xproto::BUTTON_RELEASE_EVENT,
            1,
            0,
            self.root,
            0,
            0,
            0,
        )?;
        self.conn.flush()?;
        tracing::debug!(
            window = format_args!("0x{win:x}"),
            "external click forwarded"
        );
        Ok(())
    }

    /// Park a specific `XEmbed` window offscreen without destroying it.
    ///
    /// # Errors
    /// Returns an error on X11 connection failure.
    pub fn park_xembed(&mut self, key: &AppKey) -> Result<()> {
        let Some(host) = self.xembed.as_ref() else {
            return Ok(());
        };
        if let Some(win) = host.window_for_key(key) {
            host.park_window(&self.conn, win)?;
            self.conn.flush()?;
        }
        Ok(())
    }

    /// Present Surface 1 (Tray Strip), updating EWMH `WM_NORMAL_HINTS` and visible `XEmbed` slots.
    ///
    /// # Panics
    /// Panics only if internally cached tray-host bookkeeping is poisoned (owned plain data,
    /// so not reachable in practice).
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

        // Embedded client mode: paint the toggle icon straight into the tray-owner slot.
        if let Some(tc) = self.embedded {
            let Some(gc) = self.embedded_gc else {
                return Ok(());
            };
            self.conn.configure_window(
                tc.window,
                &ConfigureWindowAux::new()
                    .width(pixmap.width())
                    .height(pixmap.height()),
            )?;
            self.refresh_embedded_anchor();
            present_pixmap(&self.conn, tc.window, gc, self.depth, pixmap)?;
            self.conn.flush()?;
            return Ok(());
        }

        if bar.mode == BarMode::Button {
            if self.surfaced.mapped.strip {
                self.conn.unmap_window(self.strip_win)?;
                self.surfaced.mapped.strip = false;
            }
            for slot in &layout.native_slots {
                if let Some(win) = self
                    .xembed
                    .as_ref()
                    .and_then(|h| h.window_for_key(&slot.key))
                {
                    self.xembed
                        .as_ref()
                        .expect("checked above")
                        .park_window(&self.conn, win)?;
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
                .height(layout.window_size.1),
        )?;
        self.restack_strip()?;
        // Update WM_NORMAL_HINTS min_width / min_height (exact trayer-srg contract for xmobar).
        update_wm_normal_hints(&self.conn, self.strip_win, self.atoms, layout.window_size)?;
        update_strut(
            &self.conn,
            self.strip_win,
            self.atoms,
            bar,
            self.strip_rect_global,
        )?;

        if !self.surfaced.mapped.strip {
            self.conn.map_window(self.strip_win)?;
            self.surfaced.mapped.strip = true;
        }

        present_pixmap(
            &self.conn,
            self.strip_win,
            self.strip_gc,
            self.depth,
            pixmap,
        )?;

        let Some(host) = self.xembed.as_ref() else {
            return Ok(());
        };
        for slot in &layout.native_slots {
            if let Some(win) = host.window_for_key(&slot.key) {
                host.reparent_to_slot(&self.conn, win, self.strip_win, slot.rect, slot.visible)?;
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
        // Park any drawer `XEmbed` children marked invisible BEFORE painting Customize/AddCustom
        // (`HANDOFF.md §0`); embedded mode hosts no children and skips straight to painting.
        if let Some(host) = self.xembed.as_ref() {
            for slot in &layout.native_slots {
                if !slot.visible
                    && let Some(win) = host.window_for_key(&slot.key)
                {
                    host.park_window(&self.conn, win)?;
                }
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
        if !self.surfaced.mapped.drawer {
            self.conn.map_window(self.drawer_win)?;
            self.surfaced.mapped.drawer = true;
            // The override-redirect drawer never gets focus: grab only Escape so it still closes.
            if let Some(kc) = escape_keycode(self.key_mapping.as_ref()) {
                let _ = self.conn.grab_key(
                    true,
                    self.root,
                    ModMask::ANY,
                    kc,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )?;
            }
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

        // Restore visible drawer `XEmbed` slots only AFTER Grid geometry & paint are finalized.
        if let Some(host) = self.xembed.as_ref() {
            for slot in &layout.native_slots {
                if slot.visible
                    && let Some(win) = host.window_for_key(&slot.key)
                {
                    host.reparent_to_slot(&self.conn, win, self.drawer_win, slot.rect, true)?;
                }
            }
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Park drawer native children and unmap the drawer & tooltip.
    ///
    /// # Errors
    /// Returns an error on X11 failure.
    ///
    /// # Panics
    /// Panics if the tray-host state is poisoned (not possible for owned plain data).
    pub fn hide_drawer(&mut self) -> Result<()> {
        if self.surfaced.mapped.drawer {
            let _ = self.conn.unmap_window(self.drawer_win);
            self.surfaced.mapped.drawer = false;
            if let Some(kc) = escape_keycode(self.key_mapping.as_ref()) {
                let _ = self.conn.ungrab_key(kc, self.root, ModMask::ANY);
            }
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
        if !surfaces.is_empty() && !self.surfaced.pointer_grabbed {
            // Grab the pointer with owner_events while a menu is open: clicks over our own
            // windows deliver normally, clicks anywhere else come back to us as dismissal
            // markers (standard menu behavior, HANDOFF.md §6). The X server releases the grab
            // automatically if this client disconnects, so input can never stay frozen.
            let grab = self
                .conn
                .grab_pointer(
                    true,
                    self.root,
                    EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    x11rb::NONE,
                    x11rb::NONE,
                    x11rb::CURRENT_TIME,
                )
                .ok()
                .and_then(|cookie| cookie.reply().ok());
            match grab.map(|reply| reply.status) {
                Some(GrabStatus::SUCCESS) => {
                    tracing::debug!("pointer grab active for menu dismissal");
                    self.surfaced.pointer_grabbed = true;
                }
                status => {
                    tracing::warn!(?status, "failed to grab pointer for menu dismissal");
                }
            }
        }
        while self.menu_windows.len() > surfaces.len() {
            if let Some((win, gc, _)) = self.menu_windows.pop() {
                let _ = self.conn.free_gc(gc);
                let _ = self.conn.destroy_window(win);
            }
        }
        let argb = find_argb_visual(&self.conn, self.screen_num).ok().flatten();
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
        if self.surfaced.pointer_grabbed {
            self.conn.ungrab_pointer(x11rb::CURRENT_TIME)?;
            self.surfaced.pointer_grabbed = false;
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Show or move the delayed tooltip popup.
    ///
    /// # Errors
    /// Returns an error on X11 failure.
    pub fn present_tooltip(&mut self, pixmap: &Pixmap, global_pos: (i32, i32)) -> Result<()> {
        // Sit under the pointer (the hovered cell), not the toggle, and stay on the monitor.
        let (px, py) = self
            .conn
            .query_pointer(self.root)?
            .reply()
            .map_or(global_pos, |p| {
                (i32::from(p.root_x), i32::from(p.root_y) + 20)
            });
        let (w, h) = (pixmap.width().cast_signed(), pixmap.height().cast_signed());
        let wa = self.work_area;
        let x = px.min(wa.right() - w).max(wa.x);
        let y = py.min(wa.bottom() - h).max(wa.y);
        self.conn.configure_window(
            self.tooltip_win,
            &ConfigureWindowAux::new()
                .x(x)
                .y(y)
                .width(pixmap.width())
                .height(pixmap.height())
                .stack_mode(StackMode::ABOVE),
        )?;
        if !self.surfaced.mapped.tooltip {
            self.conn.map_window(self.tooltip_win)?;
            self.surfaced.mapped.tooltip = true;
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
        if self.surfaced.mapped.tooltip {
            let _ = self.conn.unmap_window(self.tooltip_win);
            self.surfaced.mapped.tooltip = false;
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
            self.translate_event(&ev, &mut out);
        }
        Ok(out)
    }

    fn surface_for_window(&self, win: Window) -> Option<SurfaceKind> {
        if self.embedded.as_ref().is_some_and(|tc| win == tc.window) {
            // Embedded mode: the whole icon window is the toggle (Surface 1).
            return Some(SurfaceKind::Strip);
        }
        if win == self.strip_win {
            return Some(SurfaceKind::Strip);
        }
        if win == self.drawer_win {
            return Some(SurfaceKind::Drawer);
        }
        if win == self.root && !self.menu_windows.is_empty() {
            // Outside click while a context menu is open (pointer grab routes it to root).
            return Some(SurfaceKind::Root);
        }
        self.menu_windows
            .iter()
            .position(|(w, _, _)| *w == win)
            .map(SurfaceKind::Menu)
    }

    /// True when the pointer is over none of our windows nor the (possibly bar-embedded) toggle.
    fn pointer_outside_our_surfaces(&self) -> bool {
        let Some(p) = self
            .conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return false;
        };
        let ours = p.child != x11rb::NONE
            && ([self.drawer_win, self.strip_win, self.tooltip_win].contains(&p.child)
                || self.menu_windows.iter().any(|(w, _, _)| *w == p.child));
        !ours
            && !self
                .toggle_rect_global
                .contains(i32::from(p.root_x), i32::from(p.root_y))
    }

    /// Translate one X11 event into a platform-agnostic [`PlatformEvent`].
    ///
    /// # Panics
    /// Panics if the internal tray-host state mutex-equivalent (refill of parking bookkeeping)
    /// is poisoned; in practice all state is plain owned data and cannot be poisoned.
    #[expect(
        clippy::too_many_lines,
        reason = "single exhaustive X11 event translation match"
    )]
    fn translate_event(&mut self, ev: &Event, out: &mut Vec<PlatformEvent>) {
        match ev {
            Event::ClientMessage(msg) => {
                if let Some(Ok(Some(client))) = self
                    .xembed
                    .as_mut()
                    .map(|h| h.handle_client_message(&self.conn, msg))
                {
                    out.push(PlatformEvent::XEmbedDocked(client));
                }
            }
            Event::DestroyNotify(dn) => {
                if let Some(removed) = self
                    .xembed
                    .as_mut()
                    .and_then(|h| h.handle_destroy(dn.window))
                {
                    out.push(PlatformEvent::XEmbedDestroyed(removed.key));
                }
            }
            Event::SelectionClear(sc) => {
                let tray_selection = self.xembed.as_ref().map(|h| h.atoms().tray_selection);
                if tray_selection == Some(sc.selection) {
                    // A racing client (e.g. a restarting bar's tray module) grabbed the selection.
                    // Try to take it straight back instead of exiting; only give up if it now
                    // genuinely belongs to someone else.
                    if self
                        .xembed
                        .as_mut()
                        .and_then(|h| h.reacquire(&self.conn).ok())
                        == Some(true)
                    {
                        tracing::warn!("tray selection was taken and re-acquired");
                        out.push(PlatformEvent::Expose(SurfaceKind::Strip));
                    } else {
                        tracing::warn!("tray selection now owned by another client");
                        out.push(PlatformEvent::SelectionLost);
                    }
                }
            }
            Event::ReparentNotify(re) => {
                // Embedded mode: when the tray host dies the X server reparents our icon back to
                // the root; re-dock into whichever tray owns the selection now.
                if self
                    .embedded
                    .as_ref()
                    .is_some_and(|tc| re.window == tc.window && re.parent == self.root)
                    && let Some(tc) = self.embedded.as_mut()
                    && let Err(err) = tc.redock(&self.conn)
                {
                    // Bar still restarting: exit so the supervisor restarts us and the startup wait re-docks.
                    tracing::warn!(error = %err, "failed to re-dock into new tray owner");
                    out.push(PlatformEvent::SelectionLost);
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
                tracing::debug!(
                    window = format_args!("0x{:x}", bp.event),
                    detail = bp.detail,
                    "X11 ButtonPress"
                );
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
            // Pointer-detail and grab-mode FocusOuts are virtual (focus follows pointer, a key grab
            // activating), not the user leaving the drawer.
            Event::FocusOut(fo)
                if fo.event == self.drawer_win
                    && fo.mode == NotifyMode::NORMAL
                    && fo.detail != NotifyDetail::POINTER
                    && fo.detail != NotifyDetail::INFERIOR =>
            {
                out.push(PlatformEvent::FocusLost);
            }
            Event::XinputRawButtonPress(_)
                if self.surfaced.mapped.drawer && self.pointer_outside_our_surfaces() =>
            {
                out.push(PlatformEvent::FocusLost);
            }
            // Bars restart (new window on top) or restack themselves (polybar `wm-restack`,
            // xmobar, tint2 ...): follow them so the strip stays visible yet under fullscreen.
            Event::MapNotify(m)
                if m.event == self.root
                    && m.window != self.strip_win
                    && self.surfaced.mapped.strip =>
            {
                if let Err(err) = self.restack_strip() {
                    tracing::debug!(error = %err, "failed to restack strip over bar");
                }
            }
            Event::ConfigureNotify(c)
                if c.event == self.root
                    && Some(c.window) == self.bar_win
                    && self.surfaced.mapped.strip =>
            {
                if let Err(err) = self.restack_strip() {
                    tracing::debug!(error = %err, "failed to restack strip over bar");
                }
            }
            Event::RandrScreenChangeNotify(_) => {
                self.work_area =
                    query_monitor_geometry(&self.conn, self.screen_num, &self.monitor_name);
                out.push(PlatformEvent::MonitorChanged);
            }
            _ => {}
        }
    }

    /// Gracefully release tray resources and destroy our windows.
    ///
    /// Host mode reparents all docked `XEmbed` icons back to root; embedded mode destroys our
    /// icon window (it is ours, unlike foreign app icons).
    ///
    /// # Errors
    /// Returns an error if flushing fails.
    pub fn shutdown(&mut self) -> Result<()> {
        let _ = self.hide_menus();
        if let Some(host) = self.xembed.as_mut() {
            host.release_all_to_root(&self.conn)?;
        }
        if let Some(tc) = self.embedded.take()
            && let Some(gc) = self.embedded_gc.take()
        {
            let _ = self.conn.free_gc(gc);
            let _ = self.conn.destroy_window(tc.window);
        }
        for (win, gc) in [
            (self.tooltip_win, self.tooltip_gc),
            (self.drawer_win, self.drawer_gc),
        ] {
            let _ = self.conn.free_gc(gc);
            let _ = self.conn.destroy_window(win);
        }
        if self.xembed.is_some() {
            let _ = self.conn.free_gc(self.strip_gc);
            let _ = self.conn.destroy_window(self.strip_win);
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
    // WM_CLASS lets users exclude our popups from picom fade/shadow (`class_g = 'BetterTrayer'`).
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

/// Subscribe to XI2 raw button presses on root: unlike a pointer grab, the click still reaches
/// whatever app was clicked, and we only use it to notice clicks outside the drawer.
fn select_raw_button_presses(conn: &RustConnection, root: Window) {
    use x11rb::protocol::xinput::{self, ConnectionExt as _};
    if conn
        .xinput_xi_query_version(2, 0)
        .ok()
        .and_then(|c| c.reply().ok())
        .is_none()
    {
        tracing::warn!("XInput2 unavailable; outside clicks will not close the drawer");
        return;
    }
    let mask = xinput::EventMask {
        deviceid: xinput::Device::ALL_MASTER.into(),
        mask: vec![xinput::XIEventMask::RAW_BUTTON_PRESS],
    };
    let _ = conn.xinput_xi_select_events(root, &[mask]);
}

fn escape_keycode(mapping: Option<&(u8, u8, Vec<u32>)>) -> Option<u8> {
    let (min_kc, per_kc, keysyms) = mapping?;
    let idx = keysyms
        .chunks(usize::from(*per_kc).max(1))
        .position(|syms| syms.contains(&0xff1b))?;
    min_kc.checked_add(u8::try_from(idx).ok()?)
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

#[cfg(test)]
mod tests {
    use super::escape_keycode;

    #[test]
    fn escape_keycode_finds_row_of_escape_keysym() {
        // min keycode 8, 2 keysyms per keycode; Escape sits on keycode 9 (row 1).
        let mapping = (8, 2, vec![0, 0, 0xff1b, 0, 0x61, 0x41]);
        assert_eq!(escape_keycode(Some(&mapping)), Some(9));
        assert_eq!(escape_keycode(Some(&(8, 2, vec![0x61, 0x41]))), None);
        assert_eq!(escape_keycode(None), None);
    }
}
