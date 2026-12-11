//! X11 `XEmbed` system tray host (`_NET_SYSTEM_TRAY_S<screen>`), `XRes` PID identity, and safe reparenting.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::res::{self, ClientIdMask, ClientIdSpec};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ColormapAlloc,
    ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask, ImageFormat, PropMode,
    VisualClass, Visualid, Window, WindowClass,
};
use x11rb::wrapper::ConnectionExt as WrapperExt;

use crate::icons::RasterIcon;
use crate::model::AppKey;
use crate::ui::contract::RectI32;

const SYSTEM_TRAY_REQUEST_DOCK: u32 = 0;
const SYSTEM_TRAY_ORIENTATION_HORZ: u32 = 0;
const XEMBED_EMBEDDED_NOTIFY: u32 = 0;
const XEMBED_VERSION: u32 = 0;

/// Policy when `_NET_SYSTEM_TRAY_S<screen>` is already owned on startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraySelectionMode {
    Strict,
    Replace,
}

/// Interned X11 atoms used by the `XEmbed` tray host.
#[derive(Debug, Clone, Copy)]
pub struct TrayAtoms {
    pub tray_selection: Atom,
    pub tray_opcode: Atom,
    pub tray_orientation: Atom,
    pub tray_visual: Atom,
    pub xembed: Atom,
    pub xembed_info: Atom,
    pub manager: Atom,
    pub wm_class: Atom,
    pub net_wm_name: Atom,
    pub utf8_string: Atom,
    pub net_wm_pid: Atom,
}

impl TrayAtoms {
    /// Intern all required tray atoms on `conn`.
    ///
    /// # Errors
    /// Returns an error if any X11 `InternAtom` request fails.
    pub fn intern<C: Connection>(conn: &C, screen_num: usize) -> Result<Self> {
        let sel_name = format!("_NET_SYSTEM_TRAY_S{screen_num}");
        let intern = |name: &[u8]| -> Result<Atom> {
            Ok(conn
                .intern_atom(false, name)
                .context("sending InternAtom")?
                .reply()
                .context("waiting for InternAtom reply")?
                .atom)
        };
        Ok(Self {
            tray_selection: intern(sel_name.as_bytes())?,
            tray_opcode: intern(b"_NET_SYSTEM_TRAY_OPCODE")?,
            tray_orientation: intern(b"_NET_SYSTEM_TRAY_ORIENTATION")?,
            tray_visual: intern(b"_NET_SYSTEM_TRAY_VISUAL")?,
            xembed: intern(b"_XEMBED")?,
            xembed_info: intern(b"_XEMBED_INFO")?,
            manager: intern(b"MANAGER")?,
            wm_class: intern(b"WM_CLASS")?,
            net_wm_name: intern(b"_NET_WM_NAME")?,
            utf8_string: intern(b"UTF8_STRING")?,
            net_wm_pid: intern(b"_NET_WM_PID")?,
        })
    }
}

/// Metadata resolved for a newly docked `XEmbed` icon window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockedXEmbedClient {
    pub window: Window,
    pub key: AppKey,
    pub name: String,
    pub pid: Option<u32>,
    pub command: Vec<String>,
}

/// Manages `_NET_SYSTEM_TRAY_S<screen>` ownership, offscreen parking, and client reparenting.
pub struct XEmbedHost {
    root: Window,
    atoms: TrayAtoms,
    selection_window: Window,
    parking_window: Window,
    argb_visual: Option<(Visualid, u8, u32)>,
    clients: HashMap<Window, DockedXEmbedClient>,
    key_to_window: HashMap<AppKey, Window>,
    /// Last (parent, rect, mapped) applied per icon: re-applying an unchanged slot reparents
    /// (unmap + map) the icon, which exposes its parent and re-triggers a repaint forever.
    placed: RefCell<HashMap<Window, (Window, RectI32, bool)>>,
}

impl XEmbedHost {
    /// Acquire `_NET_SYSTEM_TRAY_S<screen>` and create the selection + offscreen parking windows.
    ///
    /// # Errors
    /// Returns an error if another tray already owns the selection in `Strict` mode, or on X11 failure.
    pub fn acquire<C: Connection>(
        conn: &C,
        screen_num: usize,
        mode: TraySelectionMode,
    ) -> Result<Self> {
        let screen = conn
            .setup()
            .roots
            .get(screen_num)
            .context("invalid X11 screen index")?;
        let root = screen.root;
        let atoms = TrayAtoms::intern(conn, screen_num)?;

        let existing = conn
            .get_selection_owner(atoms.tray_selection)
            .context("querying tray selection owner")?
            .reply()
            .context("reading tray selection owner")?
            .owner;

        if existing != x11rb::NONE && mode == TraySelectionMode::Strict {
            let pid = query_window_pid(conn, existing, atoms.net_wm_pid);
            let wm_class = read_wm_class(conn, existing, atoms.wm_class);
            bail!(
                "another system tray already owns _NET_SYSTEM_TRAY_S{screen_num} \
                 (window=0x{existing:x}, pid={pid:?}, class={wm_class:?}); \
                 disable your bar's built-in tray module or pass --replace"
            );
        }

        let argb_visual = find_argb_visual(conn, screen_num)?;

        let selection_window = create_helper_window(conn, root, argb_visual)?;
        let parking_window = create_helper_window(conn, root, argb_visual)?;

        conn.change_property32(
            PropMode::REPLACE,
            selection_window,
            atoms.tray_orientation,
            AtomEnum::CARDINAL,
            &[SYSTEM_TRAY_ORIENTATION_HORZ],
        )?;
        if let Some((visual_id, _, _)) = argb_visual {
            conn.change_property32(
                PropMode::REPLACE,
                selection_window,
                atoms.tray_visual,
                AtomEnum::VISUALID,
                &[visual_id],
            )?;
        }

        conn.set_selection_owner(selection_window, atoms.tray_selection, x11rb::CURRENT_TIME)?;
        let owner_after = conn
            .get_selection_owner(atoms.tray_selection)?
            .reply()?
            .owner;
        if owner_after != selection_window {
            bail!("failed to acquire _NET_SYSTEM_TRAY_S{screen_num} selection");
        }

        // Broadcast ICCCM MANAGER notification so running apps dock into us.
        let manager_msg = ClientMessageEvent::new(
            32,
            root,
            atoms.manager,
            [
                x11rb::CURRENT_TIME,
                atoms.tray_selection,
                selection_window,
                0,
                0,
            ],
        );
        conn.send_event(false, root, EventMask::STRUCTURE_NOTIFY, manager_msg)?;
        conn.flush()?;

        Ok(Self {
            root,
            atoms,
            selection_window,
            parking_window,
            argb_visual,
            clients: HashMap::new(),
            key_to_window: HashMap::new(),
            placed: RefCell::default(),
        })
    }

    #[must_use]
    pub const fn selection_window(&self) -> Window {
        self.selection_window
    }

    #[must_use]
    pub const fn parking_window(&self) -> Window {
        self.parking_window
    }

    #[must_use]
    pub const fn atoms(&self) -> TrayAtoms {
        self.atoms
    }

    #[must_use]
    pub const fn argb_visual(&self) -> Option<(Visualid, u8, u32)> {
        self.argb_visual
    }

    #[must_use]
    pub fn window_for_key(&self, key: &AppKey) -> Option<Window> {
        self.key_to_window.get(key).copied()
    }

    #[must_use]
    pub fn client_for_window(&self, window: Window) -> Option<&DockedXEmbedClient> {
        self.clients.get(&window)
    }

    /// Adopt already-running `XEmbed` tray windows found under the root window tree.
    ///
    /// `XEmbed` clients only issue `SYSTEM_TRAY_REQUEST_DOCK` once at startup, so icons docked into a
    /// previous tray owner (e.g. a bar's built-in tray module) never re-dock when we take over the
    /// selection. This scans the tree (bounded depth) for any foreign window carrying the
    /// `_XEMBED_INFO` property and docks it, which captures running apps like `ktts`, `copyq`,
    /// `nm-applet`, and `desk-buddy` without restarting them.
    ///
    /// # Errors
    /// Returns an error only if flushing the X11 connection fails.
    pub fn adopt_existing_xembed_windows<C: Connection>(
        &mut self,
        conn: &C,
    ) -> Result<Vec<DockedXEmbedClient>> {
        const MAX_SCAN_WINDOWS: usize = 8192;
        const MAX_SCAN_DEPTH: usize = 5;

        let mut adopted = Vec::new();
        let mut frontier = vec![(self.root, 0usize)];
        let mut scanned = 0usize;

        while let Some((win, depth)) = frontier.pop() {
            scanned += 1;
            if scanned > MAX_SCAN_WINDOWS {
                break;
            }
            if win == self.selection_window || win == self.parking_window {
                continue;
            }

            let has_xembed_info = conn
                .get_property(false, win, self.atoms.xembed_info, AtomEnum::ANY, 0, 2)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|reply| !reply.value.is_empty());

            if has_xembed_info {
                if !self.clients.contains_key(&win)
                    && let Ok(client) = self.dock_window(conn, win)
                {
                    tracing::info!(window = format_args!("0x{win:x}"), key = %client.key, "adopted existing XEmbed tray window");
                    adopted.push(client);
                }
                // Never descend into icon windows themselves.
                continue;
            }

            if depth < MAX_SCAN_DEPTH
                && let Ok(children) = conn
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

        if !adopted.is_empty() {
            conn.flush()?;
        }
        Ok(adopted)
    }

    /// Re-claim `_NET_SYSTEM_TRAY_S<screen>` after a `SelectionClear` race (e.g. a bar restart).
    ///
    /// Returns `true` when ownership is (again) ours; `false` means another client currently holds it.
    ///
    /// # Errors
    /// Returns an error on X11 request failure.
    pub fn reacquire<C: Connection>(&mut self, conn: &C) -> Result<bool> {
        conn.set_selection_owner(
            self.selection_window,
            self.atoms.tray_selection,
            x11rb::CURRENT_TIME,
        )?;
        let owner = conn
            .get_selection_owner(self.atoms.tray_selection)?
            .reply()?
            .owner;
        if owner != self.selection_window {
            return Ok(false);
        }
        // Re-announce ownership so listening clients re-dock.
        let manager_msg = ClientMessageEvent::new(
            32,
            self.root,
            self.atoms.manager,
            [
                x11rb::CURRENT_TIME,
                self.atoms.tray_selection,
                self.selection_window,
                0,
                0,
            ],
        );
        conn.send_event(false, self.root, EventMask::STRUCTURE_NOTIFY, manager_msg)?;
        conn.flush()?;
        Ok(true)
    }

    /// Handle a `ClientMessage` if it is a `SYSTEM_TRAY_REQUEST_DOCK`.
    ///
    /// # Errors
    /// Returns an error if X11 window setup fails.
    pub fn handle_client_message<C: Connection>(
        &mut self,
        conn: &C,
        msg: &ClientMessageEvent,
    ) -> Result<Option<DockedXEmbedClient>> {
        if msg.type_ != self.atoms.tray_opcode || msg.format != 32 {
            return Ok(None);
        }
        let data = msg.data.as_data32();
        let opcode = data[1];
        if opcode != SYSTEM_TRAY_REQUEST_DOCK {
            return Ok(None);
        }
        let icon_win = data[2];
        if icon_win == x11rb::NONE {
            return Ok(None);
        }
        self.dock_window(conn, icon_win).map(Some)
    }

    /// Dock a foreign `XEmbed` icon window into the offscreen parking window initially.
    ///
    /// # Errors
    /// Returns an error on fatal X11 connection failure.
    pub fn dock_window<C: Connection>(
        &mut self,
        conn: &C,
        window: Window,
    ) -> Result<DockedXEmbedClient> {
        if let Some(existing) = self.clients.get(&window) {
            return Ok(existing.clone());
        }

        // Subscribe to StructureNotify/PropertyChange on the docked icon so we catch DestroyNotify.
        let _ = conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        );
        let _ = conn.change_save_set(x11rb::protocol::xproto::SetMode::INSERT, window);
        let _ = conn.unmap_window(window);
        let _ = conn.reparent_window(window, self.parking_window, 0, 0);
        self.placed.borrow_mut().remove(&window);

        let embed_msg = ClientMessageEvent::new(
            32,
            window,
            self.atoms.xembed,
            [
                x11rb::CURRENT_TIME,
                XEMBED_EMBEDDED_NOTIFY,
                0,
                self.parking_window,
                XEMBED_VERSION,
            ],
        );
        let _ = conn.send_event(false, window, EventMask::NO_EVENT, embed_msg);
        conn.flush()?;

        let client = resolve_window_identity(conn, window, self.atoms);
        self.key_to_window.insert(client.key.clone(), window);
        self.clients.insert(window, client.clone());
        Ok(client)
    }

    /// Reparent and configure a docked icon into an exact integer slot on `target_parent`.
    ///
    /// # Errors
    /// Returns an error on X11 connection failure.
    pub fn reparent_to_slot<C: Connection>(
        &self,
        conn: &C,
        window: Window,
        target_parent: Window,
        rect: RectI32,
        map: bool,
    ) -> Result<()> {
        if !self.clients.contains_key(&window) {
            return Ok(());
        }
        let placement = (target_parent, rect, map);
        if self.placed.borrow().get(&window) == Some(&placement) {
            return Ok(());
        }
        self.placed.borrow_mut().insert(window, placement);
        let _ = conn.reparent_window(window, target_parent, rect.x as i16, rect.y as i16);
        let _ = conn.configure_window(
            window,
            &ConfigureWindowAux::new()
                .x(rect.x)
                .y(rect.y)
                .width(rect.width.max(1) as u32)
                .height(rect.height.max(1) as u32)
                .border_width(0),
        );
        if map {
            let _ = conn.map_window(window);
        } else {
            let _ = conn.unmap_window(window);
        }
        Ok(())
    }

    /// Park a docked icon offscreen without destroying it.
    ///
    /// # Errors
    /// Returns an error on X11 connection failure.
    pub fn park_window<C: Connection>(&self, conn: &C, window: Window) -> Result<()> {
        if !self.clients.contains_key(&window) {
            return Ok(());
        }
        self.placed.borrow_mut().remove(&window);
        let _ = conn.unmap_window(window);
        let _ = conn.reparent_window(window, self.parking_window, 0, 0);
        Ok(())
    }

    /// Best-effort capture of an `XEmbed` window's current contents as straight RGBA8888 for Customize mode.
    #[must_use]
    pub fn snapshot_icon_rgba<C: Connection>(
        &self,
        conn: &C,
        window: Window,
    ) -> Option<RasterIcon> {
        snapshot_window_rgba(conn, window)
    }

    /// Remove a client when it emits `DestroyNotify`.
    pub fn handle_destroy(&mut self, window: Window) -> Option<DockedXEmbedClient> {
        self.placed.borrow_mut().remove(&window);
        let removed = self.clients.remove(&window)?;
        if self.key_to_window.get(&removed.key) == Some(&window) {
            self.key_to_window.remove(&removed.key);
        }
        Some(removed)
    }

    /// Gracefully reparent all docked children back to the X11 root window before shutdown.
    ///
    /// # Errors
    /// Returns an error if flushing the X11 connection fails.
    pub fn release_all_to_root<C: Connection>(&mut self, conn: &C) -> Result<()> {
        let windows: Vec<Window> = self.clients.keys().copied().collect();
        for win in windows {
            let _ = conn.unmap_window(win);
            let _ = conn.reparent_window(win, self.root, 0, 0);
            let _ = conn.change_save_set(x11rb::protocol::xproto::SetMode::DELETE, win);
        }
        self.clients.clear();
        self.key_to_window.clear();
        self.placed.borrow_mut().clear();
        let _ =
            conn.set_selection_owner(x11rb::NONE, self.atoms.tray_selection, x11rb::CURRENT_TIME);
        let _ = conn.destroy_window(self.parking_window);
        let _ = conn.destroy_window(self.selection_window);
        conn.flush()?;
        let _ = conn.get_input_focus()?.reply();
        Ok(())
    }

    /// Blocking poll helper used by the `Xvfb` integration smoke test.
    ///
    /// # Errors
    /// Returns an error on X11 disconnect or timeout.
    pub fn poll_dock_for_test<C: Connection>(
        &mut self,
        conn: &C,
        timeout: Duration,
    ) -> Result<DockedXEmbedClient> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(ev) = conn.poll_for_event()? {
                if let Event::ClientMessage(msg) = ev
                    && let Some(client) = self.handle_client_message(conn, &msg)?
                {
                    return Ok(client);
                }
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        bail!("timed out waiting for SYSTEM_TRAY_REQUEST_DOCK")
    }
}

/// An `XEmbed` client icon window docked into an external tray owner (e.g. a bar's tray module).
///
/// This is how ordinary tray apps (such as `desk-buddy` or `copyq`) appear inside a bar without
/// ever drawing their own window: they register `_XEMBED_INFO` and send one
/// `SYSTEM_TRAY_REQUEST_DOCK` `ClientMessage` to the current `_NET_SYSTEM_TRAY_S<screen>` owner.
#[derive(Debug, Clone, Copy)]
pub struct TrayClient {
    /// The icon window we own; the tray owner embeds it into its tray area.
    pub window: Window,
    /// Window of the tray owner that currently embeds us.
    pub owner_window: Window,
    selection_atom: Atom,
    opcode_atom: Atom,
    xembed_info_atom: Atom,
}

impl TrayClient {
    /// Create an icon window and request docking into the current `_NET_SYSTEM_TRAY_S<screen>` owner.
    ///
    /// # Errors
    /// Returns an error when no tray owner is running or on X11 request failure.
    pub fn dock<C: Connection>(
        conn: &C,
        screen_num: usize,
        root: Window,
        argb: Option<(Visualid, u8, u32)>,
    ) -> Result<Self> {
        let atoms = TrayAtoms::intern(conn, screen_num)?;
        let owner = conn
            .get_selection_owner(atoms.tray_selection)?
            .reply()?
            .owner;
        if owner == x11rb::NONE {
            bail!("no system tray is running to dock into");
        }

        let win = conn.generate_id()?;
        let (depth, visual, mut aux) = if let Some((vis, d, cmap)) = argb {
            (
                d,
                vis,
                CreateWindowAux::new()
                    .background_pixel(0)
                    .border_pixel(0)
                    .colormap(cmap),
            )
        } else {
            (
                x11rb::COPY_DEPTH_FROM_PARENT,
                x11rb::COPY_FROM_PARENT,
                CreateWindowAux::new(),
            )
        };
        aux = aux.event_mask(
            EventMask::EXPOSURE
                | EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::POINTER_MOTION
                | EventMask::LEAVE_WINDOW
                | EventMask::STRUCTURE_NOTIFY,
        );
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

        // XEmbed clients advertise version + XEMBED_MAPPED before requesting the dock.
        conn.change_property32(
            PropMode::REPLACE,
            win,
            atoms.xembed_info,
            AtomEnum::CARDINAL,
            &[0, 1],
        )?;

        let msg = ClientMessageEvent::new(
            32,
            owner,
            atoms.tray_opcode,
            [0, SYSTEM_TRAY_REQUEST_DOCK, win, 0, 0],
        );
        conn.send_event(false, owner, EventMask::NO_EVENT, msg)?;
        conn.flush()?;

        Ok(Self {
            window: win,
            owner_window: owner,
            selection_atom: atoms.tray_selection,
            opcode_atom: atoms.tray_opcode,
            xembed_info_atom: atoms.xembed_info,
        })
    }

    /// Re-request docking with the current tray owner (called after the previous host died and
    /// the X server reparented our icon back to the root window).
    ///
    /// # Errors
    /// Returns an error when no tray owner is running or on X11 request failure.
    pub fn redock<C: Connection>(&mut self, conn: &C) -> Result<()> {
        let owner = conn
            .get_selection_owner(self.selection_atom)?
            .reply()?
            .owner;
        if owner == x11rb::NONE || owner == self.window {
            bail!("no system tray owner is available to re-dock into");
        }
        let _ = conn.unmap_window(self.window);
        let msg = ClientMessageEvent::new(
            32,
            owner,
            self.opcode_atom,
            [0, SYSTEM_TRAY_REQUEST_DOCK, self.window, 0, 0],
        );
        conn.send_event(false, owner, EventMask::NO_EVENT, msg)?;
        // Refresh the XEMBED mapped flag in case the new host reads it on embed.
        conn.change_property32(
            PropMode::REPLACE,
            self.window,
            self.xembed_info_atom,
            AtomEnum::CARDINAL,
            &[0, 1],
        )?;
        self.owner_window = owner;
        conn.flush()?;
        Ok(())
    }

    #[must_use]
    pub const fn xembed_info_atom(&self) -> Atom {
        self.xembed_info_atom
    }
}

/// Best-effort capture of any X11 window's current contents as straight RGBA8888.
#[must_use]
pub fn snapshot_window_rgba<C: Connection>(conn: &C, window: Window) -> Option<RasterIcon> {
    let geom = conn.get_geometry(window).ok()?.reply().ok()?;
    let w = u32::from(geom.width);
    let h = u32::from(geom.height);
    if w == 0 || h == 0 || w > 256 || h > 256 {
        return None;
    }
    let reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            window,
            0,
            0,
            geom.width,
            geom.height,
            u32::MAX,
        )
        .ok()?
        .reply()
        .ok()?;
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if reply.data.len() != expected {
        return None;
    }
    // X11 ZPixmap (24/32-bit little-endian) stores [B, G, R, A/pad].
    let mut rgba = vec![0u8; expected];
    let has_alpha = reply.depth == 32;
    let (src_chunks, _) = reply.data.as_chunks::<4>();
    let (dst_chunks, _) = rgba.as_chunks_mut::<4>();
    for (s, d) in src_chunks.iter().zip(dst_chunks.iter_mut()) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = if has_alpha { s[3] } else { 255 };
    }
    Some(RasterIcon {
        width: w,
        height: h,
        pixels: rgba.into(),
    })
}

pub(crate) fn find_argb_visual<C: Connection>(
    conn: &C,
    screen_num: usize,
) -> Result<Option<(Visualid, u8, u32)>> {
    let screen = &conn.setup().roots[screen_num];
    for depth_info in &screen.allowed_depths {
        if depth_info.depth == 32 {
            for vt in &depth_info.visuals {
                if vt.class == VisualClass::TRUE_COLOR {
                    let cmap = conn.generate_id()?;
                    conn.create_colormap(ColormapAlloc::NONE, cmap, screen.root, vt.visual_id)?;
                    return Ok(Some((vt.visual_id, 32, cmap)));
                }
            }
        }
    }
    Ok(None)
}

fn create_helper_window<C: Connection>(
    conn: &C,
    root: Window,
    argb: Option<(Visualid, u8, u32)>,
) -> Result<Window> {
    let win = conn.generate_id()?;
    let (depth, visual, aux) = if let Some((vis, d, cmap)) = argb {
        (
            d,
            vis,
            CreateWindowAux::new()
                .background_pixel(0)
                .border_pixel(0)
                .colormap(cmap)
                .override_redirect(1)
                .event_mask(EventMask::SUBSTRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        )
    } else {
        (
            x11rb::COPY_DEPTH_FROM_PARENT,
            x11rb::COPY_FROM_PARENT,
            CreateWindowAux::new()
                .override_redirect(1)
                .event_mask(EventMask::SUBSTRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        )
    };
    conn.create_window(
        depth,
        win,
        root,
        -100,
        -100,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &aux,
    )?;
    Ok(win)
}

/// Resolve stable identity (`WM_CLASS` -> `XRes` PID -> `/proc/<pid>/exe` -> window fallback).
pub(crate) fn resolve_window_identity<C: Connection>(
    conn: &C,
    window: Window,
    atoms: TrayAtoms,
) -> DockedXEmbedClient {
    let wm_class = read_wm_class(conn, window, atoms.wm_class);
    let wm_name = read_window_name(conn, window, atoms.net_wm_name, atoms.utf8_string);
    let pid = query_window_pid(conn, window, atoms.net_wm_pid);
    let (exe_basename, command) = pid.map_or((None, Vec::new()), read_proc_exe_and_cmdline);

    let key = wm_class
        .as_deref()
        .and_then(AppKey::try_new)
        .or_else(|| exe_basename.as_deref().and_then(AppKey::try_new))
        .or_else(|| wm_name.as_deref().and_then(AppKey::try_new))
        .unwrap_or_else(|| {
            AppKey::try_new(&format!("x11-win-{window:x}")).expect("hex window key is valid")
        });

    let name = wm_name
        .filter(|s| !s.trim().is_empty())
        .or_else(|| wm_class.clone().filter(|s| !s.trim().is_empty()))
        .or(exe_basename)
        .unwrap_or_else(|| key.as_str().to_owned());

    DockedXEmbedClient {
        window,
        key,
        name,
        pid,
        command,
    }
}

fn read_wm_class<C: Connection>(conn: &C, window: Window, wm_class: Atom) -> Option<String> {
    let reply = conn
        .get_property(false, window, wm_class, AtomEnum::STRING, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    if reply.value.is_empty() {
        return None;
    }
    let first = reply.value.split(|&b| b == 0).next()?;
    let text = String::from_utf8_lossy(first).trim().to_owned();
    if text.is_empty() { None } else { Some(text) }
}

fn read_window_name<C: Connection>(
    conn: &C,
    window: Window,
    net_wm_name: Atom,
    utf8_string: Atom,
) -> Option<String> {
    if let Ok(cookie) = conn.get_property(false, window, net_wm_name, utf8_string, 0, 256)
        && let Ok(reply) = cookie.reply()
        && !reply.value.is_empty()
    {
        let text = String::from_utf8_lossy(&reply.value).trim().to_owned();
        if !text.is_empty() {
            return Some(text);
        }
    }
    let reply = conn
        .get_property(false, window, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    let text = String::from_utf8_lossy(&reply.value).trim().to_owned();
    if text.is_empty() { None } else { Some(text) }
}

/// Resolve OS PID for any X11 window via `_NET_WM_PID` or `X-Resource` (`XResQueryClientIds`).
///
/// Using `XRes` handles anonymous `XEmbed` windows (such as `desk-buddy`) that never set `_NET_WM_PID`.
pub fn query_window_pid<C: Connection>(conn: &C, window: Window, net_wm_pid: Atom) -> Option<u32> {
    if let Ok(cookie) = conn.get_property(false, window, net_wm_pid, AtomEnum::CARDINAL, 0, 1)
        && let Ok(reply) = cookie.reply()
        && let Some(pid) = reply.value32().and_then(|mut it| it.next())
        && pid > 0
    {
        return Some(pid);
    }

    let spec = ClientIdSpec {
        client: window,
        mask: ClientIdMask::LOCAL_CLIENT_PID,
    };
    let reply = res::query_client_ids(conn, &[spec]).ok()?.reply().ok()?;
    for entry in reply.ids {
        if entry.spec.mask.contains(ClientIdMask::LOCAL_CLIENT_PID)
            && let Some(&pid) = entry.value.first()
            && pid > 0
        {
            return Some(pid);
        }
    }
    None
}

/// Read executable basename and command-line argv from `/proc/<pid>` on Linux.
#[must_use]
pub fn read_proc_exe_and_cmdline(pid: u32) -> (Option<String>, Vec<String>) {
    let exe_name = fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .map(|s| s.trim_end_matches(" (deleted)").to_owned());

    let cmdline = fs::read(format!("/proc/{pid}/cmdline"))
        .ok()
        .map(|bytes| {
            bytes
                .split(|&b| b == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let fallback_name = exe_name.or_else(|| {
        cmdline
            .first()
            .and_then(|arg0| Path::new(arg0).file_name())
            .map(|n| n.to_string_lossy().into_owned())
    });
    (fallback_name, cmdline)
}
