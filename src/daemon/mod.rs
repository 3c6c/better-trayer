//! Single-threaded event-driven daemon orchestrator wiring protocols, UI, IPC, and signals.

use std::collections::HashMap;
use std::env;
use std::os::fd::BorrowedFd;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use tokio::io::unix::AsyncFd;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::config::{
    AppRule, Config, KnownAppRecord, KnownAppsStore, default_config_path, default_known_apps_path,
};
use crate::discovery::{
    DetectedApp, detected_from_known, merge_detected, parse_custom_command, scan_xdg_apps,
    spawn_detached,
};
use crate::icons::IconCache;
use crate::ipc::{
    InstanceLock, IpcAppSummary, IpcRequest, IpcResponder, IpcServer, StatusSnapshot,
    default_lock_path, default_socket_path,
};
use crate::model::{
    AppKey, ItemProtocol, LiveItemInput, RunState, TrayItem, TrayState, Visibility,
};
use crate::platform::wayland::WaylandPlatform;
use crate::platform::x11::X11Platform;
use crate::platform::{ActiveBackend, Platform, PlatformEvent, SurfaceKind, detect_backend};
use crate::protocol::dbusmenu::{activate_menu_item, fetch_menu};
use crate::protocol::sni::{SniEvent, SniItemData, SniService};
use crate::protocol::xembed::{DockedXEmbedClient, TraySelectionMode};
use crate::ui::contract::{
    DrawerMode, FocusTarget, HitTarget, IconSource, LayoutMetrics, MenuTree, MouseButton, RectI32,
    ScrollAxis, Theme, UiAction, UiItem, UiSnapshot,
};
use crate::ui::input::{KeyInput, PointerClick, resolve_click, resolve_key, resolve_scroll};
use crate::ui::layout::{
    DrawerLayout, MenuSurfaceLayout, StripLayout, hit_test, layout_drawer, layout_menu_chain,
    layout_strip,
};
use crate::ui::render::Renderer;

const TOOLTIP_DELAY: Duration = Duration::from_millis(400);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Daemon startup options passed from CLI.
#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub backend: Option<ActiveBackend>,
    pub replace_tray: bool,
    pub config_path: Option<PathBuf>,
}

/// Dirty repaint flags for the three independent UI surfaces.
#[derive(Debug, Clone, Copy, Default)]
pub struct DirtyFlags {
    pub strip: bool,
    pub drawer: bool,
    pub menu: bool,
}

impl DirtyFlags {
    #[must_use]
    pub const fn any(self) -> bool {
        self.strip || self.drawer || self.menu
    }
}

/// Active SNI `com.canonical.dbusmenu` popup state.
#[derive(Debug, Clone)]
pub struct ActiveMenu {
    pub key: AppKey,
    pub service: String,
    pub path: String,
    pub cursor: (i32, i32),
    pub tree: MenuTree,
}

/// Pure, display-independent controller holding daemon state and handling [`UiAction`] mutations.
pub struct DaemonController {
    pub config_path: PathBuf,
    pub known_path: PathBuf,
    pub config: Config,
    pub known: KnownAppsStore,
    pub state: TrayState,
    pub theme: Theme,
    pub metrics: LayoutMetrics,
    pub icon_cache: IconCache,
    pub scanned_apps: Vec<DetectedApp>,
    pub sni_items: HashMap<AppKey, SniItemData>,
    pub launch_errors: HashMap<AppKey, String>,
    pub drawer_open: bool,
    pub mode: DrawerMode,
    pub filter: String,
    pub grid_scroll_row: usize,
    pub scroll_y: f32,
    pub hovered: Option<HitTarget>,
    pub pressed: Option<HitTarget>,
    pub focused: Option<FocusTarget>,
    pub custom_name: String,
    pub custom_command: String,
    pub custom_error: Option<String>,
    pub active_menu: Option<ActiveMenu>,
    pub tooltip: Option<(String, RectI32)>,
    pub dirty: DirtyFlags,
    /// Embedded single-icon client mode: `XEmbed` apps stay in the external bar's tray.
    pub embedded: bool,
}

impl DaemonController {
    /// Load configuration, seen-apps cache, and initialize [`TrayState`].
    ///
    /// # Errors
    /// Returns an error if config or known-apps files fail to load.
    pub fn load(config_path: PathBuf, known_path: PathBuf) -> Result<Self> {
        let config = Config::load_or_create(&config_path)?;
        let known = KnownAppsStore::load_or_default(&known_path)?;
        let mut state = TrayState::new(config.apps.default_visibility);

        for rule in &config.app {
            state.apply_saved_rule(&rule.id, rule.visibility);
            if rule.visibility == Visibility::Collapsed && !rule.command.is_empty() {
                state.pin_stopped(
                    rule.id.clone(),
                    rule.name
                        .clone()
                        .unwrap_or_else(|| rule.id.as_str().to_owned()),
                    rule.command.clone(),
                    rule.icon.clone(),
                );
            }
        }

        let theme = Theme::new(config.theme.resolve_palette());
        let metrics = LayoutMetrics::from_config(&config.bar, &config.drawer);

        Ok(Self {
            config_path,
            known_path,
            config,
            known,
            state,
            theme,
            metrics,
            icon_cache: IconCache::new(),
            scanned_apps: Vec::new(),
            sni_items: HashMap::new(),
            launch_errors: HashMap::new(),
            drawer_open: false,
            mode: DrawerMode::Grid,
            filter: String::new(),
            grid_scroll_row: 0,
            scroll_y: 0.0,
            hovered: None,
            pressed: None,
            focused: None,
            custom_name: String::new(),
            custom_command: String::new(),
            custom_error: None,
            active_menu: None,
            tooltip: None,
            dirty: DirtyFlags {
                strip: true,
                drawer: false,
                menu: false,
            },
            embedded: false,
        })
    }

    /// Hot-reload `config.toml` and resolved theme palette.
    ///
    /// # Errors
    /// Returns an error if `config.toml` cannot be parsed.
    pub fn reload_config(&mut self) -> Result<()> {
        let next = Config::load_or_default(&self.config_path)?;
        self.state
            .set_default_visibility(next.apps.default_visibility);
        for rule in &next.app {
            self.state.apply_saved_rule(&rule.id, rule.visibility);
        }
        self.theme = Theme::new(next.theme.resolve_palette());
        self.metrics = LayoutMetrics::from_config(&next.bar, &next.drawer);
        self.config = next;
        self.icon_cache.clear();
        self.dirty.strip = true;
        self.dirty.drawer = self.drawer_open;
        self.dirty.menu = self.active_menu.is_some();
        Ok(())
    }

    pub fn refresh_scanned_apps(&mut self) {
        self.scanned_apps = scan_xdg_apps();
    }

    pub fn on_xembed_docked(&mut self, client: DockedXEmbedClient) {
        self.launch_errors.remove(&client.key);
        self.record_known(&client.key, &client.name, &client.command, None);
        self.state.upsert_live(LiveItemInput {
            key: client.key,
            name: client.name,
            protocol: ItemProtocol::XEmbed,
            pid: client.pid,
            tooltip: None,
            command: client.command,
            attention: false,
        });
        self.dirty.strip = true;
        self.dirty.drawer = self.drawer_open;
    }

    pub fn on_xembed_destroyed(&mut self, key: &AppKey) {
        self.state.mark_disconnected(key);
        self.dirty.strip = true;
        self.dirty.drawer = self.drawer_open;
    }

    /// Upsert a live SNI client; returns any shadowed `XEmbed` key that should be parked.
    pub fn on_sni_upserted(&mut self, data: SniItemData) -> Option<AppKey> {
        let key = data.key.clone();
        self.launch_errors.remove(&key);
        self.record_known(&key, &data.name, &data.command, data.icon_name.clone());
        let shadowed = self.state.upsert_live(LiveItemInput {
            key: key.clone(),
            name: data.name.clone(),
            protocol: ItemProtocol::Sni,
            pid: data.pid,
            tooltip: data.tooltip.clone(),
            command: data.command.clone(),
            attention: data.attention,
        });
        self.sni_items.insert(key, data);
        self.dirty.strip = true;
        self.dirty.drawer = self.drawer_open;
        shadowed
    }

    pub fn on_sni_removed(&mut self, key: &AppKey) {
        self.sni_items.remove(key);
        self.state.mark_disconnected(key);
        if self.active_menu.as_ref().is_some_and(|m| &m.key == key) {
            self.active_menu = None;
            self.dirty.menu = true;
        }
        self.dirty.strip = true;
        self.dirty.drawer = self.drawer_open;
    }

    fn record_known(&mut self, key: &AppKey, name: &str, argv: &[String], icon: Option<String>) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.known.record(KnownAppRecord {
            id: key.clone(),
            name: name.to_owned(),
            argv: argv.to_vec(),
            icon,
            last_seen_unix: now,
        });
        if let Err(err) = self.known.save_atomic(&self.known_path) {
            tracing::warn!(error = %err, "failed to persist known_apps.toml");
        }
    }

    fn persist_rule(&mut self, key: &AppKey) {
        if let Some(item) = self.state.get(key) {
            self.config.upsert_app_rule(AppRule {
                id: key.clone(),
                visibility: item.visibility,
                name: item.pinned.then(|| item.name.clone()),
                command: if item.pinned {
                    item.command.clone()
                } else {
                    Vec::new()
                },
                icon: item.icon_name.clone(),
            });
        } else {
            self.config.remove_app_rule(key);
        }
        if let Err(err) = self.config.save_atomic(&self.config_path) {
            tracing::warn!(error = %err, "failed to persist config.toml");
        }
    }

    /// Apply a pure [`UiAction`], returning an optional side effect for the async daemon loop.
    #[expect(
        clippy::too_many_lines,
        reason = "single exhaustive UiAction reducer across all drawer and menu states"
    )]
    pub fn apply_action(&mut self, action: UiAction) -> ActionEffect {
        match action {
            UiAction::ToggleDrawer => {
                self.drawer_open = !self.drawer_open;
                if !self.drawer_open {
                    self.reset_ephemeral_drawer_state();
                }
                self.dirty.strip = true;
                self.dirty.drawer = true;
            }
            UiAction::CloseDrawer => {
                if self.drawer_open {
                    self.drawer_open = false;
                    self.reset_ephemeral_drawer_state();
                    self.dirty.strip = true;
                    self.dirty.drawer = true;
                }
            }
            UiAction::SetMode(next) => {
                if next == DrawerMode::Customize && self.mode == DrawerMode::Grid {
                    self.refresh_scanned_apps();
                    self.focused = Some(FocusTarget::FilterInput);
                } else if next == DrawerMode::AddCustom {
                    self.custom_error = None;
                    self.focused = Some(FocusTarget::CustomNameInput);
                } else if next == DrawerMode::Grid {
                    self.filter.clear();
                    self.scroll_y = 0.0;
                    self.custom_error = None;
                    self.focused = None;
                }
                self.mode = next;
                self.dirty.drawer = true;
            }
            UiAction::SetFilter(f) => {
                self.filter = f;
                self.scroll_y = 0.0;
                self.dirty.drawer = true;
            }
            UiAction::SetCustomName(name) => {
                self.custom_name = name;
                self.custom_error = None;
                self.dirty.drawer = true;
            }
            UiAction::SetCustomCommand(cmd) => {
                self.custom_command = cmd;
                self.custom_error = None;
                self.dirty.drawer = true;
            }
            UiAction::ScrollGridRows(delta) => {
                let next = if delta.is_negative() {
                    self.grid_scroll_row.saturating_sub(delta.unsigned_abs())
                } else {
                    self.grid_scroll_row.saturating_add(delta as usize)
                };
                if next != self.grid_scroll_row {
                    self.grid_scroll_row = next;
                    self.dirty.drawer = true;
                }
            }
            UiAction::Scroll(delta_px) => {
                self.scroll_y = (self.scroll_y + delta_px).max(0.0);
                self.dirty.drawer = true;
            }
            UiAction::SetVisibility { key, visibility } => {
                self.state.set_visibility(&key, visibility);
                self.persist_rule(&key);
                self.dirty.strip = true;
                self.dirty.drawer = true;
                if visibility == Visibility::Hidden {
                    return ActionEffect::ParkXEmbed(key);
                }
            }
            UiAction::RemoveStopped(key) => {
                self.state.one_click_remove_from_drawer(&key);
                self.persist_rule(&key);
                self.dirty.strip = true;
                self.dirty.drawer = true;
            }
            UiAction::AddDetected(key) => {
                if let Some(app) = self.merged_detected().into_iter().find(|d| d.key == key) {
                    self.state
                        .pin_stopped(app.key.clone(), app.name, app.argv, app.icon);
                    self.persist_rule(&key);
                    self.dirty.strip = true;
                    self.dirty.drawer = true;
                }
            }
            UiAction::AddCustom { name, command } => {
                let trimmed_name = name.trim();
                if trimmed_name.is_empty() {
                    self.custom_error = Some("Name is required".to_owned());
                    self.dirty.drawer = true;
                    return ActionEffect::None;
                }
                let Some(argv) = parse_custom_command(&command) else {
                    self.custom_error = Some("Invalid or empty command".to_owned());
                    self.dirty.drawer = true;
                    return ActionEffect::None;
                };
                let key = AppKey::try_new(
                    std::path::Path::new(&argv[0])
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(trimmed_name),
                )
                .or_else(|| AppKey::try_new(trimmed_name));
                let Some(key) = key else {
                    self.custom_error = Some("Name must contain letters or digits".to_owned());
                    self.dirty.drawer = true;
                    return ActionEffect::None;
                };
                self.state
                    .pin_stopped(key.clone(), trimmed_name.to_owned(), argv, None);
                self.persist_rule(&key);
                self.custom_name.clear();
                self.custom_command.clear();
                self.custom_error = None;
                self.mode = DrawerMode::Customize;
                self.dirty.strip = true;
                self.dirty.drawer = true;
            }
            UiAction::LaunchStopped(key) => {
                tracing::debug!(%key, "launch requested");
                let Some(item) = self.state.get(&key) else {
                    return ActionEffect::None;
                };
                if item.run_state != RunState::Stopped || item.command.is_empty() {
                    return ActionEffect::None;
                }
                let argv = item.command.clone();
                match spawn_detached(&argv) {
                    Ok(_pid) => {
                        self.launch_errors.remove(&key);
                        self.state.mark_starting(&key);
                        self.dirty.drawer = true;
                        return ActionEffect::WatchLaunchTimeout(key);
                    }
                    Err(err) => {
                        self.launch_errors
                            .insert(key, format!("Launch failed: {err}"));
                        self.dirty.drawer = true;
                    }
                }
            }
            UiAction::ActivateSni { key, button, x, y } => {
                // Any SNI activation closes an open menu; a repeated right-click on the same
                // app toggles the menu closed instead of reopening (HANDOFF.md §6).
                if let Some(menu) = self.active_menu.take() {
                    self.dirty.menu = true;
                    if button == MouseButton::Right && menu.key == key {
                        return ActionEffect::None;
                    }
                }
                return ActionEffect::ActivateSni { key, button, x, y };
            }
            UiAction::ScrollSni { key, delta, axis } => {
                return ActionEffect::ScrollSni { key, delta, axis };
            }
            UiAction::ClickExternalXEmbed(key) => {
                return ActionEffect::ClickExternal(key);
            }
            UiAction::OpenSubmenu(id) => {
                if let Some(menu) = &mut self.active_menu
                    && !menu.tree.open_submenu_path.contains(&id)
                {
                    menu.tree.open_submenu_path.push(id);
                    self.dirty.menu = true;
                }
            }
            UiAction::CloseSubmenu => {
                if let Some(menu) = &mut self.active_menu {
                    menu.tree.open_submenu_path.pop();
                    self.dirty.menu = true;
                }
            }
            UiAction::SelectMenuItem(id) => {
                if let Some(menu) = self.active_menu.take() {
                    self.dirty.menu = true;
                    return ActionEffect::ActivateMenuItem {
                        service: menu.service,
                        path: menu.path,
                        item_id: id,
                    };
                }
            }
            UiAction::CloseMenu => {
                if self.active_menu.take().is_some() {
                    self.dirty.menu = true;
                }
            }
        }
        ActionEffect::None
    }

    fn reset_ephemeral_drawer_state(&mut self) {
        self.mode = DrawerMode::Grid;
        self.filter.clear();
        self.scroll_y = 0.0;
        self.grid_scroll_row = 0;
        self.hovered = None;
        self.pressed = None;
        self.focused = None;
        self.tooltip = None;
        self.custom_error = None;
    }

    #[must_use]
    pub fn merged_detected(&self) -> Vec<DetectedApp> {
        let managed: Vec<AppKey> = self
            .state
            .all_items()
            .into_iter()
            .map(|i| i.key.clone())
            .collect();
        let seen = detected_from_known(&self.known.apps);
        merge_detected(&seen, &self.scanned_apps, &managed)
    }

    /// Reconcile embedded-mode externals: drop model entries whose live icon vanished.
    pub fn sync_embedded_externals(&mut self, live: &std::collections::HashSet<AppKey>) {
        if !self.embedded {
            return;
        }
        let stale: Vec<AppKey> = self
            .state
            .all_items()
            .into_iter()
            .filter(|it| it.protocol == ItemProtocol::XEmbed && !live.contains(&it.key))
            .map(|it| it.key.clone())
            .collect();
        for key in stale {
            self.on_xembed_destroyed(&key);
        }
    }

    /// Build a complete immutable [`UiSnapshot`] for rendering.
    pub fn build_snapshot(&mut self) -> UiSnapshot {
        let icon_sz = self.metrics.icon_size.max(16) as u32;
        let row_icon_sz = LayoutMetrics::ROW_ICON as u32;
        let in_customize = matches!(self.mode, DrawerMode::Customize | DrawerMode::AddCustom);

        let strip_filtered: Vec<TrayItem> =
            self.state.visible_items().into_iter().cloned().collect();
        let strip_items: Vec<UiItem> = strip_filtered
            .iter()
            .map(|it| self.make_ui_item(it, icon_sz, false))
            .collect();

        let drawer_filtered: Vec<TrayItem> =
            self.state.collapsed_items().into_iter().cloned().collect();
        let drawer_items: Vec<UiItem> = drawer_filtered
            .iter()
            .map(|it| {
                self.make_ui_item(
                    it,
                    if in_customize { row_icon_sz } else { icon_sz },
                    in_customize,
                )
            })
            .collect();

        let hidden_filtered: Vec<TrayItem> =
            self.state.hidden_items().into_iter().cloned().collect();
        let hidden_items: Vec<UiItem> = hidden_filtered
            .iter()
            .map(|it| self.make_ui_item(it, row_icon_sz, true))
            .collect();

        let detected_items: Vec<UiItem> = self
            .merged_detected()
            .into_iter()
            .map(|d| {
                let icon = d
                    .icon
                    .as_deref()
                    .and_then(|name| self.icon_cache.resolve(name, None, row_icon_sz))
                    .map_or(IconSource::FallbackGlyph, |r| IconSource::Rgba {
                        width: r.width,
                        height: r.height,
                        pixels: r.pixels,
                    });
                UiItem {
                    key: d.key,
                    name: d.name,
                    tooltip: None,
                    visibility: Visibility::Collapsed,
                    run_state: RunState::Stopped,
                    icon,
                    protocol: ItemProtocol::LauncherOnly,
                    launch_error: None,
                    disabled: false,
                    remote: false,
                }
            })
            .collect();

        UiSnapshot {
            drawer_open: self.drawer_open,
            mode: self.mode,
            filter: self.filter.clone(),
            grid_scroll_row: self.grid_scroll_row,
            scroll_y: self.scroll_y,
            strip_items,
            drawer_items,
            hidden_items,
            detected_items,
            active_menu: self.active_menu.as_ref().map(|m| m.tree.clone()),
            hovered: self.hovered.clone(),
            pressed: self.pressed.clone(),
            focused: self.focused.clone(),
            theme: self.theme.clone(),
            custom_name: self.custom_name.clone(),
            custom_command: self.custom_command.clone(),
            custom_error: self.custom_error.clone(),
            tooltip: self.tooltip.clone(),
        }
    }

    fn make_ui_item(&mut self, item: &TrayItem, size: u32, force_raster: bool) -> UiItem {
        let remote = self.embedded && item.protocol == ItemProtocol::XEmbed;
        let icon = if item.protocol == ItemProtocol::XEmbed && !force_raster && !self.embedded {
            IconSource::XEmbedSlot
        } else if let Some(sni) = self.sni_items.get(&item.key).cloned() {
            sni.resolve_icon(&mut self.icon_cache, size)
                .map_or(IconSource::FallbackGlyph, |r| IconSource::Rgba {
                    width: r.width,
                    height: r.height,
                    pixels: r.pixels,
                })
        } else if let Some(snap) = self
            .icon_cache
            // Snapshots are stored at ROW_ICON by every capture site, whatever size is drawn.
            .get_snapshot(item.key.as_str(), LayoutMetrics::ROW_ICON as u32)
        {
            IconSource::Rgba {
                width: snap.width,
                height: snap.height,
                pixels: snap.pixels,
            }
        } else if let Some(name) = item.icon_name.as_deref() {
            self.icon_cache
                .resolve(name, None, size)
                .map_or(IconSource::FallbackGlyph, |r| IconSource::Rgba {
                    width: r.width,
                    height: r.height,
                    pixels: r.pixels,
                })
        } else {
            self.icon_cache
                .resolve(item.key.as_str(), None, size)
                .map_or(IconSource::FallbackGlyph, |r| IconSource::Rgba {
                    width: r.width,
                    height: r.height,
                    pixels: r.pixels,
                })
        };

        UiItem {
            key: item.key.clone(),
            name: item.name.clone(),
            tooltip: item.tooltip.clone(),
            visibility: item.visibility,
            run_state: item.run_state,
            icon,
            protocol: item.protocol,
            launch_error: self.launch_errors.get(&item.key).cloned(),
            disabled: false,
            remote,
        }
    }

    #[must_use]
    pub fn status_snapshot(&self, strip_width: u32) -> StatusSnapshot {
        StatusSnapshot {
            width: strip_width,
            visible: self.state.visible_items().len(),
            collapsed: self.state.collapsed_items().len(),
            hidden: self.state.hidden_items().len(),
            open: self.drawer_open,
        }
    }

    #[must_use]
    pub fn ipc_app_list(&self) -> Vec<IpcAppSummary> {
        self.state
            .all_items()
            .into_iter()
            .map(|it| IpcAppSummary {
                id: it.key.clone(),
                name: it.name.clone(),
                visibility: it.visibility,
                running: matches!(it.run_state, RunState::Active | RunState::NeedsAttention),
            })
            .collect()
    }
}

/// Async side-effect requested by [`DaemonController::apply_action`].
pub enum ActionEffect {
    None,
    ParkXEmbed(AppKey),
    WatchLaunchTimeout(AppKey),
    ActivateSni {
        key: AppKey,
        button: MouseButton,
        x: i32,
        y: i32,
    },
    ScrollSni {
        key: AppKey,
        delta: i32,
        axis: ScrollAxis,
    },
    ActivateMenuItem {
        service: String,
        path: String,
        item_id: i32,
    },
    ClickExternal(AppKey),
}

/// Run the single-threaded event-driven `better-trayer` daemon until terminated.
///
/// # Errors
/// Returns an error if locking, IPC binding, display connection, or config loading fails.
#[expect(
    clippy::too_many_lines,
    reason = "top-level tokio select event loop coordinating display, SNI, IPC, timers, and signals"
)]
pub fn run_daemon(opts: DaemonOptions) -> Result<()> {
    let config_path = opts.config_path.unwrap_or_else(default_config_path);
    let known_path = default_known_apps_path();
    let _lock = InstanceLock::acquire(&default_lock_path())?;
    let sock_path = default_socket_path();

    let mut ctrl = DaemonController::load(config_path, known_path)?;
    ctrl.refresh_scanned_apps();

    let backend_choice = match opts.backend {
        Some(b) => b,
        None => detect_backend(
            env::var("WAYLAND_DISPLAY").ok().as_deref(),
            env::var("DISPLAY").ok().as_deref(),
        )?,
    };

    // Give the bar's tray module time to come up so session startup order never forces host mode.
    let wait_for_tray_owner = || -> Result<bool> {
        for _ in 0..40 {
            if X11Platform::tray_owned()? {
                return Ok(true);
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        Ok(false)
    };

    let selection_mode = if opts.replace_tray {
        TraySelectionMode::Replace
    } else {
        TraySelectionMode::Strict
    };

    let mut platform = match backend_choice {
        ActiveBackend::X11 => {
            // Bar-friendly default: when a tray already owns the selection (Polybar/i3bar tray
            // module, trayer, ...), dock a single icon into it instead of drawing our own strip.
            if !opts.replace_tray && wait_for_tray_owner()? {
                tracing::info!("existing tray detected; docking better-trayer icon into it");
                Platform::X11(Box::new(X11Platform::connect_embedded(&ctrl.config.bar)?))
            } else {
                Platform::X11(Box::new(X11Platform::connect(
                    &ctrl.config.bar,
                    selection_mode,
                )?))
            }
        }
        ActiveBackend::Wayland => {
            Platform::Wayland(Box::new(WaylandPlatform::connect(&ctrl.config.bar)?))
        }
    };
    ctrl.embedded = platform.is_embedded_icon();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("building single-threaded tokio runtime")?;

    rt.block_on(async move {
        let ipc_server = IpcServer::bind(&sock_path)?;
        let (sni_tx, mut sni_rx) = mpsc::unbounded_channel();
        let sni_service = match SniService::start(sni_tx).await {
            Ok(svc) => Some(svc),
            Err(err) => {
                tracing::warn!(error = %err, "SNI D-Bus service unavailable; continuing with XEmbed only");
                None
            }
        };

        let (ipc_req_tx, mut ipc_req_rx) = mpsc::unbounded_channel::<(IpcRequest, IpcResponder)>();
        let (launch_timeout_tx, mut launch_timeout_rx) = mpsc::unbounded_channel::<AppKey>();

        let mut renderer = Renderer::new();
        ctrl.embedded = platform.is_embedded_icon();
        if ctrl.embedded {
            scan_embedded_externals(&mut platform, &mut ctrl);
        }
        let initial_snap = ctrl.build_snapshot();
        let mut strip_layout = if platform.is_embedded_icon() {
            crate::ui::layout::layout_embedded_icon(
                platform.embedded_icon_size(),
                initial_snap.has_collapsed_items(),
                initial_snap.has_collapsed_attention(),
            )
        } else {
            layout_strip(
                &initial_snap.strip_items,
                initial_snap.has_collapsed_items(),
                initial_snap.has_collapsed_attention(),
                &ctrl.metrics,
            )
        };
        let mut drawer_layout: Option<DrawerLayout> = None;
        let mut menu_layouts: Vec<MenuSurfaceLayout> = Vec::new();

        let (status_tx, _) = watch::channel(ctrl.status_snapshot(strip_layout.window_size.0));

        // Present initial strip immediately.
        let strip_px = renderer.render_strip(&initial_snap, &strip_layout, &ctrl.metrics);
        platform.present_strip(&strip_px, &strip_layout, &ctrl.config.bar)?;
        ctrl.dirty.strip = false;

        // Duplicate the display socket fd with CLOEXEC so `AsyncFd` owns an I/O-safe handle.
        // SAFETY: `platform.raw_fd()` is a live open display socket owned by `platform`.
        let dup_display_fd = unsafe { BorrowedFd::borrow_raw(platform.raw_fd()) }
            .try_clone_to_owned()
            .context("duplicating display socket fd")?;
        // SAFETY: `dup_display_fd` is an exclusively owned `OwnedFd` valid until `display_fd` drops.
        let display_fd = unsafe { AsyncFd::register(dup_display_fd) }
            .context("registering display fd with epoll")?;

        let mut sig_term = signal(SignalKind::terminate())?;
        let mut sig_int = signal(SignalKind::interrupt())?;
        let mut sig_hup = signal(SignalKind::hangup())?;
        let mut sig_chld = signal(SignalKind::child())?;

        let mut tooltip_deadline: Option<(Instant, String, (i32, i32))> = None;
        let mut selection_lost = false;

        macro_rules! process_display_batch {
            () => {
                match platform.drain_events() {
                    Ok(events) => {
                        let count = events.len();
                        for ev in events {
                            let effect = handle_platform_event(
                                &mut ctrl,
                                ev,
                                &strip_layout,
                                drawer_layout.as_ref(),
                                &menu_layouts,
                                &mut tooltip_deadline,
                                &mut platform,
                                &mut selection_lost,
                            );
                            dispatch_effect(
                                effect,
                                &mut ctrl,
                                &mut platform,
                                sni_service.as_ref(),
                                &launch_timeout_tx,
                            ).await;
                        }
                        count
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to drain display events");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        0
                    }
                }
            };
        }

        loop {
            // Drain and dispatch everything currently pending (socket + x11rb internal queue).
            process_display_batch!();
            if selection_lost {
                tracing::warn!("lost _NET_SYSTEM_TRAY selection; releasing windows cleanly");
                break;
            }

            // Embedded mode: keep external tray entries in sync while the drawer is open
            // (drawer repaints are user-action-driven, so the tree walk stays rare).
            if platform.is_embedded_icon() && ctrl.drawer_open && ctrl.dirty.drawer {
                scan_embedded_externals(&mut platform, &mut ctrl);
            }

            // Re-render only dirty surfaces (strictly event-driven, zero idle wakeups).
            if ctrl.dirty.strip || ctrl.dirty.drawer || ctrl.dirty.menu {
                // Capture XEmbed icon snapshots right before entering Customize so rows show live icons.
                if ctrl.dirty.drawer && matches!(ctrl.mode, DrawerMode::Customize | DrawerMode::AddCustom) {
                    let keys: Vec<AppKey> = ctrl
                        .state
                        .collapsed_items()
                        .into_iter()
                        .filter(|it| it.protocol == ItemProtocol::XEmbed)
                        .map(|it| it.key.clone())
                        .collect();
                    for k in keys {
                        if let Some(icon) = platform.snapshot_xembed_icon(&k) {
                            ctrl.icon_cache
                                .insert_snapshot(k.as_str(), LayoutMetrics::ROW_ICON as u32, icon);
                        }
                    }
                }

                let snap = ctrl.build_snapshot();

                if ctrl.dirty.strip {
                    strip_layout = if platform.is_embedded_icon() {
                        crate::ui::layout::layout_embedded_icon(
                            platform.embedded_icon_size(),
                            snap.has_collapsed_items(),
                            snap.has_collapsed_attention(),
                        )
                    } else {
                        layout_strip(
                            &snap.strip_items,
                            snap.has_collapsed_items(),
                            snap.has_collapsed_attention(),
                            &ctrl.metrics,
                        )
                    };
                    let px = renderer.render_strip(&snap, &strip_layout, &ctrl.metrics);
                    // Transient X11 errors (BadWindow races with foreign icon windows, etc.)
                    // must never take the whole daemon down; log and keep serving.
                    if let Err(err) = platform.present_strip(&px, &strip_layout, &ctrl.config.bar) {
                        tracing::warn!(error = %err, "failed to present strip surface");
                    }
                    let _ = status_tx.send(ctrl.status_snapshot(strip_layout.window_size.0));
                    ctrl.dirty.strip = false;
                }

                if ctrl.dirty.drawer {
                    if ctrl.drawer_open {
                        let wa = platform.work_area();
                        let dl = layout_drawer(
                            &snap,
                            &ctrl.metrics,
                            (wa.width - 8, wa.height - ctrl.metrics.strip_height - 16),
                        );
                        ctrl.scroll_y = dl.clamped_scroll_y;
                        ctrl.grid_scroll_row = dl.grid_scroll_row;
                        let px = renderer.render_drawer(&snap, &dl, &ctrl.metrics);
                        if let Err(err) = platform.present_drawer(&px, &dl, &ctrl.metrics) {
                            tracing::warn!(error = %err, "failed to present drawer surface");
                        }
                        drawer_layout = Some(dl);
                    } else {
                        for item in ctrl.state.collapsed_items() {
                            if item.protocol == ItemProtocol::XEmbed {
                                let _ = platform.park_xembed(&item.key);
                            }
                        }
                        if let Err(err) = platform.hide_drawer() {
                            tracing::warn!(error = %err, "failed to hide drawer surface");
                        }
                        drawer_layout = None;
                        tooltip_deadline = None;
                    }
                    let _ = status_tx.send(ctrl.status_snapshot(strip_layout.window_size.0));
                    ctrl.dirty.drawer = false;
                }

                if ctrl.dirty.menu {
                    if let Some(menu) = &ctrl.active_menu {
                        let wa = platform.work_area();
                        let layouts = layout_menu_chain(&menu.tree, menu.cursor, wa);
                        let menu_pixmaps: Vec<(tiny_skia::Pixmap, MenuSurfaceLayout)> = layouts
                            .iter()
                            .enumerate()
                            .map(|(idx, ml)| {
                                (
                                    renderer.render_menu(
                                        &menu.tree,
                                        idx,
                                        ml,
                                        &snap,
                                        &ctrl.metrics.font_family,
                                    ),
                                    ml.clone(),
                                )
                            })
                            .collect();
                        if let Err(err) = platform.present_menus(&menu_pixmaps) {
                            tracing::warn!(error = %err, "failed to present menu surface");
                        }
                        menu_layouts = layouts;
                    } else if let Err(err) = platform.hide_menus() {
                        tracing::warn!(error = %err, "failed to hide menu surfaces");
                        menu_layouts.clear();
                    }
                    ctrl.dirty.menu = false;
                }
            }

            // x11rb reply() calls during rendering/scanning swallow queued events into its
            // internal buffer (consuming the socket's EPOLLET edge). Drain until the queue and
            // socket are both empty, otherwise the daemon parks with unprocessed events forever.
            loop {
                let n = process_display_batch!();
                if selection_lost {
                    break;
                }
                if n == 0 {
                    break;
                }
            }
            if selection_lost {
                tracing::warn!("lost _NET_SYSTEM_TRAY selection; releasing windows cleanly");
                break;
            }
            // Events drained above may have changed state: render now, not on the next wakeup.
            if ctrl.dirty.strip || ctrl.dirty.drawer || ctrl.dirty.menu {
                continue;
            }

            let sleep_tooltip = async {
                if let Some((deadline, _, _)) = &tooltip_deadline {
                    tokio::time::sleep_until(*deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            tokio::select! {
                _ = sig_term.recv() => {
                    tracing::info!("received SIGTERM; shutting down cleanly");
                    break;
                }
                _ = sig_int.recv() => {
                    tracing::info!("received SIGINT; shutting down cleanly");
                    break;
                }
                _ = sig_hup.recv() => {
                    if let Err(err) = ctrl.reload_config() {
                        tracing::warn!(error = %err, "config reload failed on SIGHUP");
                    }
                }
                _ = sig_chld.recv() => {
                    reap_exited_children();
                }
                () = sleep_tooltip => {
                    if let Some((_, text, pos)) = tooltip_deadline.take() {
                        let px = renderer.render_tooltip(&text, &ctrl.theme, &ctrl.metrics.font_family);
                        let _ = platform.present_tooltip(&px, pos);
                    }
                }
                Some(timed_out_key) = launch_timeout_rx.recv() => {
                    if ctrl.state.get(&timed_out_key).is_some_and(|it| it.run_state == RunState::Starting) {
                        ctrl.state.finish_starting_timeout(&timed_out_key);
                        ctrl.launch_errors.insert(timed_out_key, "Launch timed out".to_owned());
                        ctrl.dirty.drawer = ctrl.drawer_open;
                    }
                }
                Ok(conn) = ipc_server.accept() => {
                    let tx = ipc_req_tx.clone();
                    tokio::spawn(async move {
                        if let Ok(pair) = conn.read_request().await {
                            let _ = tx.send(pair);
                        }
                    });
                }
                Some((req, responder)) = ipc_req_rx.recv() => {
                    handle_ipc_request(
                        &mut ctrl,
                        req,
                        responder,
                        &status_tx,
                        strip_layout.window_size.0,
                    ).await;
                }
                Some(sni_ev) = sni_rx.recv() => {
                    match sni_ev {
                        SniEvent::ItemUpserted(data) => {
                            if let Some(shadowed) = ctrl.on_sni_upserted(*data) {
                                let _ = platform.park_xembed(&shadowed);
                            }
                        }
                        SniEvent::ItemRemoved { key, .. } => {
                            ctrl.on_sni_removed(&key);
                        }
                    }
                }
                res = display_fd.readable() => {
                    match res {
                        // Readiness only marks the socket as pending; the batch processor below
                        // drains and dispatches. x11rb reply() calls during processing swallow
                        // queued events into its internal buffer (consuming the EPOLLET edge),
                        // so relying on readiness alone can stall the daemon forever.
                        Ok(mut guard) => guard.clear_ready(),
                        Err(err) => {
                            tracing::error!(error = %err, "display socket readiness failed; shutting down");
                            break;
                        }
                    }
                }
            }
        }

        platform.shutdown()?;
        Ok(())
    })
}

async fn handle_ipc_request(
    ctrl: &mut DaemonController,
    req: IpcRequest,
    responder: IpcResponder,
    status_tx: &watch::Sender<StatusSnapshot>,
    strip_width: u32,
) {
    match req {
        IpcRequest::Toggle => {
            ctrl.apply_action(UiAction::ToggleDrawer);
            let _ = responder.send(&crate::ipc::IpcResponse::Ok).await;
        }
        IpcRequest::Open => {
            if !ctrl.drawer_open {
                ctrl.apply_action(UiAction::ToggleDrawer);
            }
            let _ = responder.send(&crate::ipc::IpcResponse::Ok).await;
        }
        IpcRequest::Close => {
            ctrl.apply_action(UiAction::CloseDrawer);
            let _ = responder.send(&crate::ipc::IpcResponse::Ok).await;
        }
        IpcRequest::Status => {
            let st = ctrl.status_snapshot(strip_width);
            let _ = responder.send(&crate::ipc::IpcResponse::Status(st)).await;
        }
        IpcRequest::SubscribeSpacer => {
            let rx = status_tx.subscribe();
            tokio::spawn(async move {
                let _ = responder.serve_spacer_stream(rx).await;
            });
        }
        IpcRequest::List => {
            let items = ctrl.ipc_app_list();
            let _ = responder
                .send(&crate::ipc::IpcResponse::List { items })
                .await;
        }
        IpcRequest::SetVisibility { id, visibility } => {
            if let Some(key) = AppKey::try_new(&id) {
                ctrl.apply_action(UiAction::SetVisibility { key, visibility });
                let _ = responder.send(&crate::ipc::IpcResponse::Ok).await;
            } else {
                let _ = responder
                    .send(&crate::ipc::IpcResponse::Error {
                        message: format!("invalid app id: {id:?}"),
                    })
                    .await;
            }
        }
        IpcRequest::Reload => match ctrl.reload_config() {
            Ok(()) => {
                let _ = responder.send(&crate::ipc::IpcResponse::Ok).await;
            }
            Err(err) => {
                let _ = responder
                    .send(&crate::ipc::IpcResponse::Error {
                        message: err.to_string(),
                    })
                    .await;
            }
        },
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "routes one platform event with active layouts and timer state"
)]
#[expect(
    clippy::too_many_lines,
    reason = "single exhaustive platform event router"
)]
fn handle_platform_event(
    ctrl: &mut DaemonController,
    ev: PlatformEvent,
    strip_layout: &StripLayout,
    drawer_layout: Option<&DrawerLayout>,
    menu_layouts: &[MenuSurfaceLayout],
    tooltip_deadline: &mut Option<(Instant, String, (i32, i32))>,
    platform: &mut Platform,
    selection_lost: &mut bool,
) -> ActionEffect {
    match ev {
        PlatformEvent::XEmbedDocked(client) => {
            ctrl.on_xembed_docked(client);
            ActionEffect::None
        }
        PlatformEvent::XEmbedDestroyed(key) => {
            ctrl.on_xembed_destroyed(&key);
            ActionEffect::None
        }
        PlatformEvent::SelectionLost => {
            *selection_lost = true;
            ActionEffect::None
        }
        PlatformEvent::Expose(surface) => {
            match surface {
                SurfaceKind::Strip => {
                    // Embedded mode: the bar re-exposed our icon, so its position (and possibly
                    // the whole tray layout) changed — refresh external positions.
                    scan_embedded_externals(platform, ctrl);
                    ctrl.dirty.strip = true;
                }
                SurfaceKind::Drawer => ctrl.dirty.drawer = ctrl.drawer_open,
                SurfaceKind::Menu(_) => ctrl.dirty.menu = ctrl.active_menu.is_some(),
                SurfaceKind::Root => {}
            }
            ActionEffect::None
        }
        PlatformEvent::MonitorChanged => {
            ctrl.dirty.strip = true;
            ctrl.dirty.drawer = ctrl.drawer_open;
            ActionEffect::None
        }
        PlatformEvent::FocusLost => {
            if ctrl.active_menu.is_none() {
                ctrl.apply_action(UiAction::CloseDrawer)
            } else {
                ActionEffect::None
            }
        }
        PlatformEvent::PointerLeave { surface } => {
            *tooltip_deadline = None;
            let _ = platform.hide_tooltip();
            if ctrl.hovered.take().is_some() || ctrl.pressed.take().is_some() {
                match surface {
                    SurfaceKind::Strip => ctrl.dirty.strip = true,
                    SurfaceKind::Drawer => ctrl.dirty.drawer = ctrl.drawer_open,
                    SurfaceKind::Menu(_) => ctrl.dirty.menu = ctrl.active_menu.is_some(),
                    SurfaceKind::Root => {}
                }
            }
            ActionEffect::None
        }
        PlatformEvent::PointerMove { surface, x, y } => {
            let regions = regions_for_surface(surface, strip_layout, drawer_layout, menu_layouts);
            let next = hit_test(regions, x, y).cloned();
            if next != ctrl.hovered {
                ctrl.hovered.clone_from(&next);
                *tooltip_deadline = None;
                let _ = platform.hide_tooltip();
                if let Some(HitTarget::AppCell(key)) = &next
                    && let Some(item) = ctrl.state.get(key).cloned()
                {
                    let tip_text = ctrl.make_ui_item(&item, 16, true).effective_tooltip();
                    let anchor = platform.toggle_global_rect();
                    *tooltip_deadline = Some((
                        Instant::now() + TOOLTIP_DELAY,
                        tip_text,
                        (anchor.x, anchor.bottom() + 8),
                    ));
                }
                match surface {
                    SurfaceKind::Strip => ctrl.dirty.strip = true,
                    SurfaceKind::Drawer => ctrl.dirty.drawer = ctrl.drawer_open,
                    SurfaceKind::Menu(_) => ctrl.dirty.menu = ctrl.active_menu.is_some(),
                    SurfaceKind::Root => {}
                }
            }
            ActionEffect::None
        }
        PlatformEvent::PointerButton {
            surface,
            x,
            y,
            global_x,
            global_y,
            button,
            pressed,
        } => {
            tracing::debug!(?surface, x, y, ?button, pressed, "pointer button event");
            let regions = regions_for_surface(surface, strip_layout, drawer_layout, menu_layouts);
            if pressed {
                if surface == SurfaceKind::Root && ctrl.active_menu.is_some() {
                    // Click outside an open context menu dismisses it (HANDOFF.md §6).
                    ctrl.apply_action(UiAction::CloseMenu);
                    return ActionEffect::None;
                }
                let target = hit_test(regions, x, y).cloned();
                tracing::debug!(target = ?target, "pointer press hit target");
                if let Some(t) = &target {
                    match t {
                        HitTarget::FilterInput => ctrl.focused = Some(FocusTarget::FilterInput),
                        HitTarget::CustomNameInput => {
                            ctrl.focused = Some(FocusTarget::CustomNameInput);
                        }
                        HitTarget::CustomCommandInput => {
                            ctrl.focused = Some(FocusTarget::CustomCommandInput);
                        }
                        _ => {}
                    }
                }
                ctrl.pressed = target;
                match surface {
                    SurfaceKind::Strip => ctrl.dirty.strip = true,
                    SurfaceKind::Drawer => ctrl.dirty.drawer = ctrl.drawer_open,
                    SurfaceKind::Menu(_) => ctrl.dirty.menu = ctrl.active_menu.is_some(),
                    SurfaceKind::Root => {}
                }
                ActionEffect::None
            } else {
                let prev_pressed = ctrl.pressed.take();
                let snap = ctrl.build_snapshot();
                let action = resolve_click(
                    &snap,
                    regions,
                    prev_pressed.as_ref(),
                    PointerClick {
                        x,
                        y,
                        global_x,
                        global_y,
                        button,
                    },
                );
                match surface {
                    SurfaceKind::Strip => ctrl.dirty.strip = true,
                    SurfaceKind::Drawer => ctrl.dirty.drawer = ctrl.drawer_open,
                    SurfaceKind::Menu(_) => ctrl.dirty.menu = ctrl.active_menu.is_some(),
                    SurfaceKind::Root => {}
                }
                if let Some(act) = action {
                    ctrl.apply_action(act)
                } else {
                    ActionEffect::None
                }
            }
        }
        PlatformEvent::PointerScroll {
            surface,
            x,
            y,
            delta_steps,
            axis,
        } => {
            let regions = regions_for_surface(surface, strip_layout, drawer_layout, menu_layouts);
            let snap = ctrl.build_snapshot();
            if let Some(act) = resolve_scroll(&snap, regions, x, y, delta_steps, axis) {
                ctrl.apply_action(act)
            } else {
                ActionEffect::None
            }
        }
        PlatformEvent::Key(key) => {
            if matches!(key, KeyInput::Tab { .. }) && ctrl.mode == DrawerMode::AddCustom {
                ctrl.focused = match ctrl.focused {
                    Some(FocusTarget::CustomNameInput) => Some(FocusTarget::CustomCommandInput),
                    Some(FocusTarget::CustomCommandInput) => Some(FocusTarget::CustomCancel),
                    Some(FocusTarget::CustomCancel) => Some(FocusTarget::CustomAdd),
                    _ => Some(FocusTarget::CustomNameInput),
                };
                ctrl.dirty.drawer = true;
                return ActionEffect::None;
            }
            let snap = ctrl.build_snapshot();
            if let Some(act) = resolve_key(&snap, &key) {
                ctrl.apply_action(act)
            } else {
                ActionEffect::None
            }
        }
    }
}

fn regions_for_surface<'a>(
    surface: SurfaceKind,
    strip: &'a StripLayout,
    drawer: Option<&'a DrawerLayout>,
    menus: &'a [MenuSurfaceLayout],
) -> &'a [crate::ui::contract::HitRegion] {
    match surface {
        SurfaceKind::Strip => &strip.hit_regions,
        SurfaceKind::Drawer => drawer.map_or(&[], |d| d.hit_regions.as_slice()),
        SurfaceKind::Menu(idx) => menus.get(idx).map_or(&[], |m| m.hit_regions.as_slice()),
        // Root clicks are dismissal markers with no hit regions.
        SurfaceKind::Root => &[],
    }
}

async fn dispatch_effect(
    effect: ActionEffect,
    ctrl: &mut DaemonController,
    platform: &mut Platform,
    sni: Option<&SniService>,
    launch_timeout_tx: &mpsc::UnboundedSender<AppKey>,
) {
    match effect {
        ActionEffect::None => {}
        ActionEffect::ParkXEmbed(key) => {
            let _ = platform.park_xembed(&key);
        }
        ActionEffect::WatchLaunchTimeout(key) => {
            let tx = launch_timeout_tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(LAUNCH_TIMEOUT).await;
                let _ = tx.send(key);
            });
        }
        ActionEffect::ActivateSni { key, button, x, y } => {
            let Some(sni) = sni else { return };
            if button == MouseButton::Right
                && let Some(item) = ctrl.sni_items.get(&key).cloned()
                && let Some(menu_path) = item.menu_path
            {
                match fetch_menu(
                    sni.connection(),
                    &item.bus_name,
                    &menu_path,
                    &mut ctrl.icon_cache,
                )
                .await
                {
                    Ok(tree) if !tree.items.is_empty() => {
                        ctrl.active_menu = Some(ActiveMenu {
                            key,
                            service: item.bus_name,
                            path: menu_path,
                            cursor: (x, y),
                            tree,
                        });
                        ctrl.dirty.menu = true;
                        return;
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "DBusMenu fetch failed; falling back to ContextMenu");
                    }
                    Ok(_) => {}
                }
            }
            if let Err(err) = sni.activate(&key, button, x, y).await {
                tracing::warn!(error = %err, %key, "SNI activation failed");
            }
        }
        ActionEffect::ScrollSni { key, delta, axis } => {
            if let Some(sni) = sni {
                let _ = sni.scroll(&key, delta, axis).await;
            }
        }
        ActionEffect::ClickExternal(key) => {
            if let Err(err) = platform.click_external_xembed(&key) {
                tracing::warn!(error = %err, %key, "failed to forward click to external tray icon");
            }
        }
        ActionEffect::ActivateMenuItem {
            service,
            path,
            item_id,
        } => {
            if let Some(sni) = sni {
                let _ = activate_menu_item(sni.connection(), &service, &path, item_id).await;
            }
        }
    }
}

/// Scan the external tray for live `XEmbed` icons, bind them into the model, and prune stale ones.
fn scan_embedded_externals(platform: &mut Platform, ctrl: &mut DaemonController) {
    if !platform.is_embedded_icon() {
        return;
    }
    match platform.scan_external_xembed() {
        Ok(clients) => {
            let mut live = std::collections::HashSet::new();
            for client in clients {
                live.insert(client.key.clone());
                let already_live = ctrl.state.get(&client.key).is_some_and(|it| {
                    it.protocol == crate::model::ItemProtocol::XEmbed
                        && matches!(it.run_state, crate::model::RunState::Active)
                });
                // Re-capture every scan: an icon docked moments ago may not have painted yet.
                if let Some(icon) = platform.snapshot_external_icon(&client.key) {
                    ctrl.icon_cache.insert_snapshot(
                        client.key.as_str(),
                        crate::ui::contract::LayoutMetrics::ROW_ICON as u32,
                        icon,
                    );
                }
                if already_live {
                    continue;
                }
                ctrl.on_xembed_docked(client);
            }
            ctrl.sync_embedded_externals(&live);
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to scan external tray icons");
        }
    }
}

fn reap_exited_children() {
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: `waitpid(-1, &mut status, WNOHANG)` reaps any exited child without blocking.
        let pid = unsafe { libc::waitpid(-1, &raw mut status, libc::WNOHANG) };
        if pid <= 0 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn daemon_controller_handles_add_custom_visibility_and_persistence() {
        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let known_path = dir.path().join("known_apps.toml");

        let mut ctrl = DaemonController::load(cfg_path.clone(), known_path).unwrap();

        // Empty command is rejected inline without changing mode.
        ctrl.mode = DrawerMode::AddCustom;
        ctrl.apply_action(UiAction::AddCustom {
            name: "Bad".into(),
            command: "   ".into(),
        });
        assert!(ctrl.custom_error.is_some());
        assert_eq!(ctrl.mode, DrawerMode::AddCustom);

        // Valid custom app pins stopped into Collapsed and persists to config.toml.
        ctrl.apply_action(UiAction::AddCustom {
            name: "Kokoro TTS".into(),
            command: "/home/felix/.cargo/bin/ktts daemon".into(),
        });
        assert_eq!(ctrl.mode, DrawerMode::Customize);
        let key = AppKey::try_new("ktts").unwrap();
        assert_eq!(
            ctrl.state.get(&key).unwrap().visibility,
            Visibility::Collapsed
        );
        assert_eq!(ctrl.state.get(&key).unwrap().run_state, RunState::Stopped);

        let reloaded = Config::load_or_default(&cfg_path).unwrap();
        assert!(reloaded.app.iter().any(|r| r.id == key));

        // Removing stopped item removes it from both state and config.toml.
        ctrl.apply_action(UiAction::RemoveStopped(key.clone()));
        assert!(ctrl.state.get(&key).is_none());
        let reloaded2 = Config::load_or_default(&cfg_path).unwrap();
        assert!(!reloaded2.app.iter().any(|r| r.id == key));
    }
}
