//! Pure `core <-> ui` data contract, theme derivations, and geometry primitives.
//!
//! All coordinates are integer pixels (scale 1 logical pixels scaled consistently by platform).
//! No X11, Wayland, or D-Bus types appear in this module.

use std::sync::Arc;

use crate::config::{BarConfig, Color, DrawerConfig, Edge, Palette};
use crate::model::{AppKey, ItemProtocol, RunState, Visibility};

/// Integer half-open rectangle `[x, x + width) x [y, y + height)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RectI32 {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl RectI32 {
    #[must_use]
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    #[must_use]
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    #[must_use]
    pub const fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    #[must_use]
    pub const fn contains_rect(self, inner: Self) -> bool {
        inner.x >= self.x
            && inner.y >= self.y
            && inner.right() <= self.right()
            && inner.bottom() <= self.bottom()
    }

    #[must_use]
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 {
            Some(Self::new(x0, y0, x1 - x0, y1 - y0))
        } else {
            None
        }
    }
}

/// Mouse button for pointer activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

/// Scroll direction axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollAxis {
    Vertical,
    Horizontal,
}

/// Active mode of Surface 2 (the anchored overflow drawer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DrawerMode {
    #[default]
    Grid,
    Customize,
    AddCustom,
}

/// Icon source for rendering an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconSource {
    /// Live X11 `XEmbed` child window reparented into this integer slot; renderer leaves inner slot untouched.
    XEmbedSlot,
    /// Straight (unpremultiplied) RGBA8888 raster pixels.
    Rgba {
        width: u32,
        height: u32,
        pixels: Arc<[u8]>,
    },
    /// Built-in monochrome vector fallback glyph.
    FallbackGlyph,
}

/// Theme wrapper over [`Palette`] providing derived surface states from `HANDOFF.md §1`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Theme {
    pub palette: Palette,
}

impl Theme {
    #[must_use]
    pub const fn new(palette: Palette) -> Self {
        Self { palette }
    }

    /// Blend `fg` over `bg` using linear alpha `t` in `0.0..=1.0`.
    #[must_use]
    pub fn blend(fg: Color, bg: Color, t: f32) -> Color {
        let t = t.clamp(0.0, 1.0);
        let inv = 1.0 - t;
        let mix = |a: u8, b: u8| -> u8 {
            (f32::from(a) * t + f32::from(b) * inv)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Color::rgb(mix(fg.r, bg.r), mix(fg.g, bg.g), mix(fg.b, bg.b))
    }

    #[must_use]
    pub const fn hover(&self) -> Color {
        self.palette.surface
    }

    #[must_use]
    pub fn pressed(&self) -> Color {
        Self::blend(self.palette.accent, self.palette.bg, 0.16)
    }

    #[must_use]
    pub fn selected(&self) -> Color {
        Self::blend(self.palette.accent, self.palette.bg, 0.12)
    }

    #[must_use]
    pub fn selected_border(&self) -> Color {
        Self::blend(self.palette.accent, self.palette.bg, 0.55)
    }

    #[must_use]
    pub fn destructive_hover(&self) -> Color {
        Self::blend(self.palette.red, self.palette.bg, 0.16)
    }

    /// Readable secondary text (`60% muted + 40% fg`).
    #[must_use]
    pub fn secondary_text(&self) -> Color {
        Self::blend(self.palette.muted, self.palette.fg, 0.60)
    }
}

/// Geometry and typography metrics derived from configuration and display scale.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutMetrics {
    pub strip_height: i32,
    pub bar_edge: Edge,
    pub icon_size: i32,
    pub grid_columns: i32,
    pub cell_size: i32,
    pub drawer_max_height: i32,
    pub font_family: String,
    pub font_size: f32,
    pub scale_factor: f32,
}

impl LayoutMetrics {
    pub const HAIRLINE: i32 = 1;
    pub const STRIP_PAD_X: i32 = 2;
    pub const STRIP_PAD_Y: i32 = 1;
    pub const STRIP_GAP: i32 = 2;
    pub const STRIP_CELL_RADIUS: f32 = 4.0;

    pub const GRID_GAP: i32 = 4;
    pub const GRID_PADDING: i32 = 8;
    pub const GRID_CELL_RADIUS: f32 = 5.0;
    pub const GRID_TOOLBAR_H: i32 = 36;
    pub const GRID_TOOLBAR_INSET_X: i32 = 12;

    pub const POPUP_RADIUS: f32 = 8.0;
    pub const TOOLTIP_RADIUS: f32 = 4.0;
    pub const TOOLTIP_H: i32 = 25;
    pub const TOOLTIP_PAD_X: i32 = 8;
    pub const BUTTON_RADIUS: f32 = 4.0;
    pub const INPUT_RADIUS: f32 = 5.0;
    pub const DOT_DIAMETER: i32 = 4;
    pub const ANCHOR_GAP: i32 = 4;
    pub const MONITOR_MARGIN: i32 = 4;

    pub const CUSTOMIZE_WIDTH: i32 = 360;
    pub const CUSTOMIZE_HEADER_H: i32 = 44;
    pub const CUSTOMIZE_FOOTER_H: i32 = 40;
    pub const CUSTOMIZE_PAD_X: i32 = 10;
    pub const CUSTOMIZE_PAD_Y: i32 = 8;
    pub const SECTION_HEADING_H: i32 = 24;
    pub const SECTION_GAP: i32 = 8;
    pub const ROW_H: i32 = 36;
    pub const ROW_ICON: i32 = 20;
    pub const ROW_PAD_X: i32 = 8;
    pub const TEXT_BTN_W: i32 = 48;
    pub const ICON_BTN_W: i32 = 28;
    pub const BTN_H: i32 = 28;
    pub const ACTION_GAP: i32 = 4;
    pub const SCROLLBAR_W: i32 = 3;
    pub const SCROLL_STEP_PX: f32 = 36.0;

    pub const CUSTOM_INPUT_H: i32 = 30;
    pub const CUSTOM_LABEL_H: i32 = 14;
    pub const CUSTOM_LABEL_GAP: i32 = 4;
    pub const CUSTOM_FIELD_GAP: i32 = 8;
    pub const CUSTOM_BTN_W: i32 = 64;

    pub const MENU_RADIUS: f32 = 7.0;
    pub const MENU_PAD: i32 = 4;
    pub const MENU_ROW_H: i32 = 28;
    pub const MENU_SEP_H: i32 = 9;
    pub const MENU_MIN_W: i32 = 192;
    pub const MENU_MAX_W: i32 = 320;
    pub const MENU_ROW_INSET_X: i32 = 8;
    pub const MENU_PREFIX_W: i32 = 16;
    pub const MENU_PREFIX_GAP: i32 = 8;
    pub const MENU_SUBMENU_GAP: i32 = 2;

    #[must_use]
    pub fn from_config(bar: &BarConfig, drawer: &DrawerConfig) -> Self {
        Self {
            strip_height: bar.height.clamp(16, 96).cast_signed(),
            bar_edge: bar.edge,
            icon_size: bar.icon_size.clamp(12, 64).cast_signed(),
            grid_columns: drawer.grid_columns.clamp(1, 10).cast_signed(),
            cell_size: drawer.cell_size.clamp(20, 96).cast_signed(),
            drawer_max_height: drawer.max_height.clamp(160, 1200).cast_signed(),
            font_family: drawer.font_family.clone(),
            font_size: drawer.font_size.clamp(8.0, 24.0),
            scale_factor: 1.0,
        }
    }

    #[must_use]
    pub fn strip_cell_size(&self) -> i32 {
        (self.strip_height.clamp(16, 96) - 2).max(14)
    }

    #[must_use]
    pub fn strip_icon_size(&self) -> i32 {
        let cell = self.strip_cell_size();
        let max_fit = (cell - 2).max(12);
        let derived = (self.strip_height.clamp(16, 96) - 10).clamp(12, 86);
        self.icon_size
            .min(max_fit)
            .max(12)
            .min(derived.max(self.icon_size.min(max_fit)))
    }
}

impl Default for LayoutMetrics {
    fn default() -> Self {
        Self::from_config(&BarConfig::default(), &DrawerConfig::default())
    }
}

/// Renderable tray item inside Strip or Drawer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiItem {
    pub key: AppKey,
    pub name: String,
    pub tooltip: Option<String>,
    pub visibility: Visibility,
    pub run_state: RunState,
    pub icon: IconSource,
    pub protocol: ItemProtocol,
    pub launch_error: Option<String>,
    pub disabled: bool,
    /// Live `XEmbed` app hosted by an external tray (embedded mode): clicks are forwarded via XTEST.
    pub remote: bool,
}

impl UiItem {
    #[must_use]
    pub fn effective_tooltip(&self) -> String {
        if let Some(err) = &self.launch_error {
            return format!("{} · {err}", self.name);
        }
        match self.run_state {
            RunState::Stopped => format!("{} · Not running", self.name),
            RunState::Starting => format!("{} · Starting…", self.name),
            RunState::Active | RunState::NeedsAttention => {
                self.tooltip.clone().unwrap_or_else(|| self.name.clone())
            }
        }
    }
}

/// Toggle decoration on an SNI `com.canonical.dbusmenu` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MenuToggle {
    #[default]
    None,
    Checkmark(bool),
    Radio(bool),
}

/// Single entry in an SNI `DBusMenu` tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuNode {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub toggle: MenuToggle,
    pub icon: Option<IconSource>,
    pub children: Vec<MenuNode>,
}

/// Active SNI context menu state (root menu + open submenu ID chain).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuTree {
    pub items: Vec<MenuNode>,
    pub open_submenu_path: Vec<i32>,
}

/// Interactive hit-test target across Strip, Drawer, and Menu surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitTarget {
    DrawerToggle,
    Customize,
    Done,
    OpenAddCustom,
    AppCell(AppKey),
    HideApp(AppKey),
    RemoveApp(AppKey),
    MoveToDrawer(AppKey),
    MoveToBar(AppKey),
    AddDetected(AppKey),
    FilterInput,
    ClearFilter,
    CustomNameInput,
    CustomCommandInput,
    CustomAdd,
    CustomCancel,
    MenuItem { id: i32, has_submenu: bool },
    Scrollbar,
}

/// Keyboard focus target inside the Drawer / Menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusTarget {
    DrawerToggle,
    AppCell(AppKey),
    Customize,
    Done,
    FilterInput,
    OpenAddCustom,
    CustomNameInput,
    CustomCommandInput,
    CustomCancel,
    CustomAdd,
    MenuItem(i32),
}

/// Native `XEmbed` child window slot emitted by layout for X11 placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSlot {
    pub key: AppKey,
    pub rect: RectI32,
    pub visible: bool,
}

/// Interactive region emitted by layout for pointer hit-testing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitRegion {
    pub rect: RectI32,
    pub target: HitTarget,
    pub disabled: bool,
}

/// Which logical section a Customize row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomizeSectionKind {
    InDrawer,
    OnBar,
    Hidden,
    Detected,
}

/// Complete immutable snapshot consumed by `ui::layout` and `ui::render`.
#[derive(Debug, Clone, PartialEq)]
pub struct UiSnapshot {
    pub drawer_open: bool,
    pub mode: DrawerMode,
    pub filter: String,
    /// Whole-row scroll offset for Grid mode (prevents clipped `XEmbed` children).
    pub grid_scroll_row: usize,
    /// Pixel scroll offset for Customize / `AddCustom` list viewport.
    pub scroll_y: f32,
    pub strip_items: Vec<UiItem>,
    pub drawer_items: Vec<UiItem>,
    pub hidden_items: Vec<UiItem>,
    pub detected_items: Vec<UiItem>,
    pub active_menu: Option<MenuTree>,
    pub hovered: Option<HitTarget>,
    pub pressed: Option<HitTarget>,
    pub focused: Option<FocusTarget>,
    pub theme: Theme,
    pub custom_name: String,
    pub custom_command: String,
    pub custom_error: Option<String>,
    /// Delayed hover tooltip `(text, anchor_rect_surface_local)`.
    pub tooltip: Option<(String, RectI32)>,
}

impl UiSnapshot {
    #[must_use]
    pub fn empty_for_mode(mode: DrawerMode, theme: Theme) -> Self {
        Self {
            drawer_open: true,
            mode,
            filter: String::new(),
            grid_scroll_row: 0,
            scroll_y: 0.0,
            strip_items: Vec::new(),
            drawer_items: Vec::new(),
            hidden_items: Vec::new(),
            detected_items: Vec::new(),
            active_menu: None,
            hovered: None,
            pressed: None,
            focused: None,
            theme,
            custom_name: String::new(),
            custom_command: String::new(),
            custom_error: None,
            tooltip: None,
        }
    }

    #[must_use]
    pub fn has_collapsed_attention(&self) -> bool {
        self.drawer_items
            .iter()
            .any(|item| item.run_state == RunState::NeedsAttention)
    }

    #[must_use]
    pub fn has_collapsed_items(&self) -> bool {
        !self.drawer_items.is_empty()
    }
}

/// Actions emitted by `ui::input` back to the daemon controller.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    ToggleDrawer,
    CloseDrawer,
    SetMode(DrawerMode),
    SetFilter(String),
    SetCustomName(String),
    SetCustomCommand(String),
    ScrollGridRows(isize),
    Scroll(f32),
    LaunchStopped(AppKey),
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
    SetVisibility {
        key: AppKey,
        visibility: Visibility,
    },
    RemoveStopped(AppKey),
    AddDetected(AppKey),
    AddCustom {
        name: String,
        command: String,
    },
    ClickExternalXEmbed(AppKey),
    OpenSubmenu(i32),
    CloseSubmenu,
    SelectMenuItem(i32),
    CloseMenu,
}
