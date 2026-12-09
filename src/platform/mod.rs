//! Display server backends (`X11` and `Wayland`) and runtime backend selection.

pub mod wayland;
pub mod x11;

use anyhow::{Result, bail};
use tiny_skia::Pixmap;

use crate::config::BarConfig;
use crate::icons::RasterIcon;
use crate::model::AppKey;
use crate::protocol::xembed::DockedXEmbedClient;
use crate::ui::contract::{LayoutMetrics, MouseButton, RectI32, ScrollAxis};
use crate::ui::input::KeyInput;
use crate::ui::layout::{DrawerLayout, MenuSurfaceLayout, StripLayout};

/// Active display backend chosen at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveBackend {
    X11,
    Wayland,
}

/// Detect display backend from environment variables (`WAYLAND_DISPLAY` preferred over `DISPLAY`).
///
/// # Errors
/// Returns an error when neither `WAYLAND_DISPLAY` nor `DISPLAY` is set.
pub fn detect_backend(
    wayland_display: Option<&str>,
    x11_display: Option<&str>,
) -> Result<ActiveBackend> {
    if wayland_display.is_some_and(|v| !v.is_empty()) {
        Ok(ActiveBackend::Wayland)
    } else if x11_display.is_some_and(|v| !v.is_empty()) {
        Ok(ActiveBackend::X11)
    } else {
        bail!("neither WAYLAND_DISPLAY nor DISPLAY is set")
    }
}

/// Identifies which UI surface generated a pointer or expose event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceKind {
    Strip,
    Drawer,
    Menu(usize),
    /// The root window, monitored only while a context menu is open (outside click).
    Root,
}

/// Unified platform events consumed by the daemon event loop.
#[derive(Debug, Clone)]
pub enum PlatformEvent {
    XEmbedDocked(DockedXEmbedClient),
    XEmbedDestroyed(AppKey),
    SelectionLost,
    PointerMove {
        surface: SurfaceKind,
        x: i32,
        y: i32,
    },
    PointerLeave {
        surface: SurfaceKind,
    },
    PointerButton {
        surface: SurfaceKind,
        x: i32,
        y: i32,
        global_x: i32,
        global_y: i32,
        button: MouseButton,
        pressed: bool,
    },
    PointerScroll {
        surface: SurfaceKind,
        x: i32,
        y: i32,
        delta_steps: i32,
        axis: ScrollAxis,
    },
    Key(KeyInput),
    FocusLost,
    Expose(SurfaceKind),
    MonitorChanged,
}

/// Runtime display backend abstraction (implemented by X11 and Wayland).
pub enum Platform {
    X11(Box<x11::X11Platform>),
    Wayland(Box<wayland::WaylandPlatform>),
}

impl Platform {
    /// Drain any already-queued platform events without blocking.
    ///
    /// # Errors
    /// Returns an error if the display server connection fails.
    pub fn drain_events(&mut self) -> Result<Vec<PlatformEvent>> {
        match self {
            Self::X11(p) => p.drain_events(),
            Self::Wayland(p) => p.drain_events(),
        }
    }

    /// Raw file descriptor of the display socket for `tokio::io::unix::AsyncFd` readiness.
    #[must_use]
    pub fn raw_fd(&self) -> std::os::fd::RawFd {
        match self {
            Self::X11(p) => p.raw_fd(),
            Self::Wayland(p) => p.raw_fd(),
        }
    }

    /// `true` when running as an embedded single icon inside an external tray owner.
    #[must_use]
    pub fn is_embedded_icon(&self) -> bool {
        match self {
            Self::X11(p) => p.is_embedded_icon(),
            Self::Wayland(_) => false,
        }
    }

    /// Scan the external tray owner for live `XEmbed` icons (embedded mode only).
    ///
    /// # Errors
    /// Returns an error on display connection failure.
    pub fn scan_external_xembed(&mut self) -> Result<Vec<DockedXEmbedClient>> {
        match self {
            Self::X11(p) => p.scan_external_xembed(),
            Self::Wayland(_) => Ok(Vec::new()),
        }
    }

    /// Pixel snapshot of a live external tray icon (embedded mode only).
    #[must_use]
    pub fn snapshot_external_icon(&self, key: &AppKey) -> Option<RasterIcon> {
        match self {
            Self::X11(p) => p.snapshot_external_icon(key),
            Self::Wayland(_) => None,
        }
    }

    /// Forward a click to a live external tray icon via `XTest` (embedded mode only).
    ///
    /// # Errors
    /// Returns an error on X11 request failure.
    pub fn click_external_xembed(&mut self, key: &AppKey) -> Result<()> {
        match self {
            Self::X11(p) => p.click_external_xembed(key),
            Self::Wayland(_) => Ok(()),
        }
    }

    /// Current pixel size of the embedded icon window (host mode returns the default).
    #[must_use]
    pub fn embedded_icon_size(&self) -> i32 {
        match self {
            Self::X11(p) => p.embedded_icon_size(),
            Self::Wayland(_) => 24,
        }
    }

    #[must_use]
    pub fn work_area(&self) -> RectI32 {
        match self {
            Self::X11(p) => p.work_area(),
            Self::Wayland(p) => p.work_area(),
        }
    }

    #[must_use]
    pub fn toggle_global_rect(&self) -> RectI32 {
        match self {
            Self::X11(p) => p.toggle_global_rect(),
            Self::Wayland(p) => p.toggle_global_rect(),
        }
    }

    /// Capture an `XEmbed` window snapshot (returns `None` on Wayland).
    #[must_use]
    pub fn snapshot_xembed_icon(&self, key: &AppKey) -> Option<RasterIcon> {
        match self {
            Self::X11(p) => p.snapshot_xembed_icon(key),
            Self::Wayland(_) => None,
        }
    }

    /// Park an `XEmbed` window explicitly (e.g. when hidden or shadowed by SNI).
    ///
    /// # Errors
    /// Returns an error on X11 connection failure.
    pub fn park_xembed(&mut self, key: &AppKey) -> Result<()> {
        match self {
            Self::X11(p) => p.park_xembed(key),
            Self::Wayland(_) => Ok(()),
        }
    }

    /// Present Surface 1 (Tray Strip) and position visible native slots.
    ///
    /// # Errors
    /// Returns an error on display server failure.
    pub fn present_strip(
        &mut self,
        pixmap: &Pixmap,
        layout: &StripLayout,
        bar: &BarConfig,
    ) -> Result<()> {
        match self {
            Self::X11(p) => p.present_strip(pixmap, layout, bar),
            Self::Wayland(p) => p.present_strip(pixmap, layout, bar),
        }
    }

    /// Present Surface 2 (Overflow Drawer) anchored to the toggle button.
    ///
    /// # Errors
    /// Returns an error on display server failure.
    pub fn present_drawer(
        &mut self,
        pixmap: &Pixmap,
        layout: &DrawerLayout,
        metrics: &LayoutMetrics,
    ) -> Result<()> {
        match self {
            Self::X11(p) => p.present_drawer(pixmap, layout, metrics),
            Self::Wayland(p) => p.present_drawer(pixmap, layout, metrics),
        }
    }

    /// Park drawer native children and unmap the drawer & tooltip.
    ///
    /// # Errors
    /// Returns an error on display server failure.
    pub fn hide_drawer(&mut self) -> Result<()> {
        match self {
            Self::X11(p) => p.hide_drawer(),
            Self::Wayland(p) => p.hide_drawer(),
        }
    }

    /// Present Surface 3 (SNI Context Menu chain).
    ///
    /// # Errors
    /// Returns an error on display server failure.
    pub fn present_menus(&mut self, surfaces: &[(Pixmap, MenuSurfaceLayout)]) -> Result<()> {
        match self {
            Self::X11(p) => p.present_menus(surfaces),
            Self::Wayland(p) => p.present_menus(surfaces),
        }
    }

    /// Hide all SNI Context Menu surfaces.
    ///
    /// # Errors
    /// Returns an error on display server failure.
    pub fn hide_menus(&mut self) -> Result<()> {
        match self {
            Self::X11(p) => p.hide_menus(),
            Self::Wayland(p) => p.hide_menus(),
        }
    }

    /// Present delayed tooltip popup.
    ///
    /// # Errors
    /// Returns an error on display server failure.
    pub fn present_tooltip(&mut self, pixmap: &Pixmap, global_pos: (i32, i32)) -> Result<()> {
        match self {
            Self::X11(p) => p.present_tooltip(pixmap, global_pos),
            Self::Wayland(p) => p.present_tooltip(pixmap, global_pos),
        }
    }

    /// Hide delayed tooltip popup.
    ///
    /// # Errors
    /// Returns an error on display server failure.
    pub fn hide_tooltip(&mut self) -> Result<()> {
        match self {
            Self::X11(p) => p.hide_tooltip(),
            Self::Wayland(p) => p.hide_tooltip(),
        }
    }

    /// Gracefully tear down surfaces and release any docked `XEmbed` children back to root.
    ///
    /// # Errors
    /// Returns an error on display server flush failure.
    pub fn shutdown(&mut self) -> Result<()> {
        match self {
            Self::X11(p) => p.shutdown(),
            Self::Wayland(p) => p.shutdown(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_detection_prefers_wayland_then_x11_and_errors_when_absent() {
        assert_eq!(
            detect_backend(Some("wayland-0"), Some(":0")).unwrap(),
            ActiveBackend::Wayland
        );
        assert_eq!(
            detect_backend(None, Some(":0")).unwrap(),
            ActiveBackend::X11
        );
        assert_eq!(
            detect_backend(Some(""), Some(":0")).unwrap(),
            ActiveBackend::X11
        );
        assert!(detect_backend(None, None).is_err());
    }
}
