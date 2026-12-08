//! Placeholder Wayland backend stub — implemented in Milestone 4.

use std::os::fd::RawFd;

use anyhow::{Result, bail};
use tiny_skia::Pixmap;

use crate::config::BarConfig;
use crate::platform::PlatformEvent;
use crate::ui::contract::{LayoutMetrics, RectI32};
use crate::ui::layout::{DrawerLayout, MenuSurfaceLayout, StripLayout};

/// Wayland `wlr-layer-shell` backend placeholder until Milestone 4.
pub struct WaylandPlatform;

impl WaylandPlatform {
    /// Connect to Wayland (`zwlr_layer_shell_v1`).
    ///
    /// # Errors
    /// Always returns an error in this milestone stub.
    pub fn connect(_bar: &BarConfig) -> Result<Self> {
        bail!("Wayland backend pending Milestone 4")
    }

    #[must_use]
    pub const fn raw_fd(&self) -> RawFd {
        -1
    }

    #[must_use]
    pub const fn work_area(&self) -> RectI32 {
        RectI32::new(0, 0, 1920, 1080)
    }

    #[must_use]
    pub const fn toggle_global_rect(&self) -> RectI32 {
        RectI32::new(0, 0, 24, 24)
    }

    /// # Errors
    /// Never fails in stub.
    pub fn drain_events(&mut self) -> Result<Vec<PlatformEvent>> {
        Ok(Vec::new())
    }

    /// # Errors
    /// Never fails in stub.
    pub fn present_strip(&mut self, _: &Pixmap, _: &StripLayout, _: &BarConfig) -> Result<()> {
        Ok(())
    }

    /// # Errors
    /// Never fails in stub.
    pub fn present_drawer(
        &mut self,
        _: &Pixmap,
        _: &DrawerLayout,
        _: &LayoutMetrics,
    ) -> Result<()> {
        Ok(())
    }

    /// # Errors
    /// Never fails in stub.
    pub fn hide_drawer(&mut self) -> Result<()> {
        Ok(())
    }

    /// # Errors
    /// Never fails in stub.
    pub fn present_menus(&mut self, _: &[(Pixmap, MenuSurfaceLayout)]) -> Result<()> {
        Ok(())
    }

    /// # Errors
    /// Never fails in stub.
    pub fn hide_menus(&mut self) -> Result<()> {
        Ok(())
    }

    /// # Errors
    /// Never fails in stub.
    pub fn present_tooltip(&mut self, _: &Pixmap, _: (i32, i32)) -> Result<()> {
        Ok(())
    }

    /// # Errors
    /// Never fails in stub.
    pub fn hide_tooltip(&mut self) -> Result<()> {
        Ok(())
    }

    /// # Errors
    /// Never fails in stub.
    pub fn shutdown(&mut self) -> Result<()> {
        Ok(())
    }
}
