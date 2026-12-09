//! Pure deterministic layout, integer slot placement, popup anchoring, and hit-testing (`HANDOFF.md §2–§9`).

use crate::config::Edge;
use crate::model::{ItemProtocol, RunState};
use crate::ui::contract::{
    CustomizeSectionKind, DrawerMode, HitRegion, HitTarget, LayoutMetrics, MenuNode, MenuToggle,
    MenuTree, NativeSlot, RectI32, UiItem, UiSnapshot,
};

/// Computed geometry for Surface 1 (Tray Strip).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripLayout {
    pub window_size: (u32, u32),
    pub toggle_rect: RectI32,
    pub toggle_dot_rect: Option<RectI32>,
    pub item_cells: Vec<StripCellLayout>,
    pub native_slots: Vec<NativeSlot>,
    pub hit_regions: Vec<HitRegion>,
}

/// Geometry of one visible item cell on the Strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripCellLayout {
    pub item_index: usize,
    pub cell_rect: RectI32,
    pub icon_rect: RectI32,
}

/// Geometry of one cell in Drawer Grid mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridCellLayout {
    pub item_index: usize,
    pub row_index: usize,
    pub cell_rect: RectI32,
    pub icon_rect: RectI32,
    pub indicator_rect: RectI32,
}

/// Geometry of one section header in Customize mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionHeaderLayout {
    pub kind: CustomizeSectionKind,
    pub title: String,
    pub rect: RectI32,
}

/// Action button placement inside a Customize list row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowButtonLayout {
    pub rect: RectI32,
    pub target: HitTarget,
    pub label: Option<&'static str>,
    pub disabled: bool,
    pub is_danger_hover: bool,
}

/// Geometry of one item row in Customize / `AddCustom` mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomizeRowLayout {
    pub kind: CustomizeSectionKind,
    pub item_index: usize,
    pub row_rect: RectI32,
    pub icon_rect: RectI32,
    pub dot_rect: RectI32,
    pub name_rect: RectI32,
    pub buttons: Vec<RowButtonLayout>,
}

/// Geometry of the inline `+ Custom` form in `DrawerMode::AddCustom`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddCustomFormLayout {
    pub container_rect: RectI32,
    pub name_label_rect: RectI32,
    pub name_input_rect: RectI32,
    pub command_label_rect: RectI32,
    pub command_input_rect: RectI32,
    pub error_rect: Option<RectI32>,
    pub cancel_btn_rect: RectI32,
    pub add_btn_rect: RectI32,
    pub add_disabled: bool,
    pub divider_y: i32,
}

/// Computed geometry for Surface 2 (Expandable Overflow Drawer across all 3 modes).
#[derive(Debug, Clone, PartialEq)]
pub struct DrawerLayout {
    pub window_size: (u32, u32),
    pub mode: DrawerMode,
    pub viewport_rect: RectI32,
    /// Grid mode fields
    pub grid_cols: i32,
    pub grid_total_rows: usize,
    pub grid_visible_rows: usize,
    pub grid_scroll_row: usize,
    pub grid_cells: Vec<GridCellLayout>,
    pub grid_empty_rect: Option<RectI32>,
    pub toolbar_divider_y: i32,
    pub toolbar_rect: RectI32,
    /// Customize / `AddCustom` fields
    pub header_rect: Option<RectI32>,
    pub filter_rect: Option<RectI32>,
    pub add_custom_btn_rect: Option<RectI32>,
    pub add_form: Option<AddCustomFormLayout>,
    pub section_headers: Vec<SectionHeaderLayout>,
    pub rows: Vec<CustomizeRowLayout>,
    pub no_matches_rect: Option<RectI32>,
    pub clear_filter_rect: Option<RectI32>,
    pub footer_rect: Option<RectI32>,
    pub done_btn_rect: Option<RectI32>,
    pub summary_text: String,
    /// Scroll metrics
    pub clamped_scroll_y: f32,
    pub max_scroll_y: f32,
    pub scrollbar_thumb: Option<RectI32>,
    /// Unified placement & input outputs
    pub native_slots: Vec<NativeSlot>,
    pub hit_regions: Vec<HitRegion>,
}

/// Geometry of one menu row in Surface 3 (SNI Context Menu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRowLayout {
    pub node_id: i32,
    pub separator: bool,
    pub enabled: bool,
    pub has_submenu: bool,
    pub toggle: MenuToggle,
    pub row_rect: RectI32,
    pub toggle_rect: Option<RectI32>,
    pub icon_rect: Option<RectI32>,
    pub label_rect: RectI32,
    pub arrow_rect: Option<RectI32>,
}

/// Computed geometry for one menu surface (root or open submenu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSurfaceLayout {
    pub window_size: (u32, u32),
    pub global_pos: (i32, i32),
    pub rows: Vec<MenuRowLayout>,
    pub hit_regions: Vec<HitRegion>,
}

/// Layout Surface 1 (Always-Visible Tray Strip) per `HANDOFF.md §2`.
#[must_use]
pub fn layout_strip(
    visible_items: &[UiItem],
    has_collapsed: bool,
    has_attention: bool,
    metrics: &LayoutMetrics,
) -> StripLayout {
    let h = metrics.strip_height.clamp(16, 96);
    let cell = metrics.strip_cell_size();
    let gap = LayoutMetrics::STRIP_GAP;
    let pad_x = LayoutMetrics::STRIP_PAD_X;
    let pad_y = LayoutMetrics::STRIP_PAD_Y;
    let icon = metrics.strip_icon_size();

    let count = i32::try_from(visible_items.len()).unwrap_or(i32::MAX - 1) + 1;
    let width = 2 * pad_x + count * cell + (count - 1) * gap;

    let toggle_rect = RectI32::new(pad_x, pad_y, cell, cell);
    // Avoid colliding with the 12px chevron at minimum strip heights (<20px).
    let show_dot = has_attention || (has_collapsed && h >= 20);
    let toggle_dot_rect = if show_dot {
        let dot = if h < 20 {
            3
        } else {
            LayoutMetrics::DOT_DIAMETER
        };
        Some(RectI32::new(
            toggle_rect.right() - dot - 2,
            toggle_rect.y + 2,
            dot,
            dot,
        ))
    } else {
        None
    };

    let mut hit_regions = Vec::with_capacity(visible_items.len() + 1);
    hit_regions.push(HitRegion {
        rect: toggle_rect,
        target: HitTarget::DrawerToggle,
        disabled: false,
    });

    let mut item_cells = Vec::with_capacity(visible_items.len());
    let mut native_slots = Vec::new();

    for (idx, item) in visible_items.iter().enumerate() {
        let idx_i32 = i32::try_from(idx).unwrap_or(i32::MAX - 1);
        let x = pad_x + (idx_i32 + 1) * (cell + gap);
        let cell_rect = RectI32::new(x, pad_y, cell, cell);
        let icon_x = cell_rect.x + (cell - icon) / 2;
        let icon_y = cell_rect.y + (cell - icon) / 2;
        let icon_rect = RectI32::new(icon_x, icon_y, icon, icon);

        item_cells.push(StripCellLayout {
            item_index: idx,
            cell_rect,
            icon_rect,
        });

        if item.protocol == ItemProtocol::XEmbed {
            native_slots.push(NativeSlot {
                key: item.key.clone(),
                rect: icon_rect,
                visible: true,
            });
        } else {
            hit_regions.push(HitRegion {
                rect: cell_rect,
                target: HitTarget::AppCell(item.key.clone()),
                disabled: item.disabled,
            });
        }
    }

    StripLayout {
        window_size: (width.max(1) as u32, h.max(1) as u32),
        toggle_rect,
        toggle_dot_rect,
        item_cells,
        native_slots,
        hit_regions,
    }
}

/// Layout for the embedded single-icon mode: the entire surface is the toggle button, docked
/// into an external tray (e.g. Polybar's tray module) like any other tray app.
#[must_use]
pub fn layout_embedded_icon(size: i32, has_collapsed: bool, has_attention: bool) -> StripLayout {
    let s = size.clamp(12, 96);
    let full = RectI32::new(0, 0, s, s);
    // Existence dot is omitted below 20px to avoid colliding with the chevron (`HANDOFF.md §2`);
    // the attention dot always keeps a smaller reserved gutter.
    let show_dot = has_attention || (has_collapsed && s >= 20);
    let dot_d = if s < 20 {
        3
    } else {
        LayoutMetrics::DOT_DIAMETER
    };
    let toggle_dot_rect = if show_dot {
        Some(RectI32::new(s - dot_d - 2, 2, dot_d, dot_d))
    } else {
        None
    };

    StripLayout {
        window_size: (s as u32, s as u32),
        toggle_rect: full,
        toggle_dot_rect,
        item_cells: Vec::new(),
        native_slots: Vec::new(),
        hit_regions: vec![HitRegion {
            rect: full,
            target: HitTarget::DrawerToggle,
            disabled: false,
        }],
    }
}

/// Layout Surface 2 (Overflow Drawer) in its active mode (`Grid`, `Customize`, or `AddCustom`).
#[must_use]
pub fn layout_drawer(
    snapshot: &UiSnapshot,
    metrics: &LayoutMetrics,
    available_size: (i32, i32),
) -> DrawerLayout {
    match snapshot.mode {
        DrawerMode::Grid => layout_drawer_grid(snapshot, metrics, available_size),
        DrawerMode::Customize | DrawerMode::AddCustom => {
            layout_drawer_customize(snapshot, metrics, available_size)
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "single cohesive grid layout calculation"
)]
fn layout_drawer_grid(
    snapshot: &UiSnapshot,
    metrics: &LayoutMetrics,
    available_size: (i32, i32),
) -> DrawerLayout {
    let border = LayoutMetrics::HAIRLINE;
    let pad = LayoutMetrics::GRID_PADDING;
    let gap = LayoutMetrics::GRID_GAP;
    let toolbar_h = LayoutMetrics::GRID_TOOLBAR_H;
    let avail_w = available_size.0.max(64);
    let avail_h = available_size.1.max(91);

    let icon_size = metrics.icon_size.clamp(12, 64);
    // Reserve indicator gutter below icon so indicator NEVER overlaps XEmbed slot.
    let min_cell_for_icon = icon_size + 14;
    let cell = metrics.cell_size.max(min_cell_for_icon);

    let max_cols_for_width = ((avail_w - 2 * border - 2 * pad + gap) / (cell + gap)).max(1);
    let cols = metrics.grid_columns.clamp(1, 10).min(max_cols_for_width);

    let width = 2 * border + 2 * pad + cols * cell + (cols - 1) * gap;
    let item_count = i32::try_from(snapshot.drawer_items.len()).unwrap_or(i32::MAX);
    let total_rows = if item_count == 0 {
        1
    } else {
        (item_count + cols - 1) / cols
    };
    let grid_h = total_rows * cell + (total_rows - 1) * gap;
    let natural_h = 2 * border + 2 * pad + grid_h + border + toolbar_h;
    let popup_h = natural_h.min(metrics.drawer_max_height).min(avail_h);

    let viewport_y = border + pad;
    let toolbar_divider_y = popup_h - border - toolbar_h - border;
    let viewport_h = (toolbar_divider_y - viewport_y - pad).max(cell);
    let viewport_rect = RectI32::new(
        border + pad,
        viewport_y,
        width - 2 * (border + pad),
        viewport_h,
    );

    // Whole-row scrolling only (`HANDOFF.md §3`) so XEmbed children are never clipped.
    let visible_rows = (((viewport_h + gap) / (cell + gap)).max(1)) as usize;
    let total_rows_usize = total_rows as usize;
    let max_scroll_row = total_rows_usize.saturating_sub(visible_rows);
    let scroll_row = snapshot.grid_scroll_row.min(max_scroll_row);

    let mut grid_cells = Vec::new();
    let mut native_slots = Vec::new();
    let mut hit_regions = Vec::new();

    let toolbar_rect = RectI32::new(
        border,
        toolbar_divider_y + border,
        width - 2 * border,
        toolbar_h,
    );
    hit_regions.push(HitRegion {
        rect: toolbar_rect,
        target: HitTarget::Customize,
        disabled: false,
    });

    let grid_empty_rect = if snapshot.drawer_items.is_empty() {
        Some(RectI32::new(
            border + pad,
            viewport_y,
            width - 2 * (border + pad),
            cell,
        ))
    } else {
        None
    };

    for (idx, item) in snapshot.drawer_items.iter().enumerate() {
        let row = idx / (cols as usize);
        let col = i32::try_from(idx % (cols as usize)).unwrap_or(0);
        let is_visible_row = row >= scroll_row && row < scroll_row + visible_rows;

        if !is_visible_row {
            if item.protocol == ItemProtocol::XEmbed {
                native_slots.push(NativeSlot {
                    key: item.key.clone(),
                    rect: RectI32::default(),
                    visible: false,
                });
            }
            continue;
        }

        let vis_row = i32::try_from(row - scroll_row).unwrap_or(0);
        let cx = border + pad + col * (cell + gap);
        let cy = viewport_y + vis_row * (cell + gap);
        let cell_rect = RectI32::new(cx, cy, cell, cell);

        // Default 36px cell + 16px icon -> icon at (10,10,16,16), indicator at (16,29,4,4).
        let icon_x = cell_rect.x + (cell - icon_size) / 2;
        let top_space = (cell - icon_size - LayoutMetrics::DOT_DIAMETER - 3).max(4);
        let icon_y = if cell == 36 && icon_size == 16 {
            cell_rect.y + 10
        } else {
            cell_rect.y + top_space / 2
        };
        let icon_rect = RectI32::new(icon_x, icon_y, icon_size, icon_size);
        let dot = LayoutMetrics::DOT_DIAMETER;
        let indicator_x = cell_rect.x + (cell - dot) / 2;
        let indicator_y = (icon_rect.bottom() + 3).min(cell_rect.bottom() - dot - 1);
        let indicator_rect = RectI32::new(indicator_x, indicator_y, dot, dot);

        grid_cells.push(GridCellLayout {
            item_index: idx,
            row_index: row,
            cell_rect,
            icon_rect,
            indicator_rect,
        });

        if item.protocol == ItemProtocol::XEmbed {
            native_slots.push(NativeSlot {
                key: item.key.clone(),
                rect: icon_rect,
                visible: true,
            });
            // Hover on the outer frame still works; native clicks go to child window directly.
            hit_regions.push(HitRegion {
                rect: cell_rect,
                target: HitTarget::AppCell(item.key.clone()),
                disabled: item.disabled,
            });
        } else {
            hit_regions.push(HitRegion {
                rect: cell_rect,
                target: HitTarget::AppCell(item.key.clone()),
                disabled: item.disabled,
            });
        }
    }

    let scrollbar_thumb = if total_rows_usize > visible_rows {
        let track_h = viewport_h as f32;
        let thumb_h =
            ((visible_rows as f32 / total_rows_usize as f32) * track_h).clamp(16.0, track_h);
        let frac = if max_scroll_row == 0 {
            0.0
        } else {
            scroll_row as f32 / max_scroll_row as f32
        };
        let thumb_y = viewport_y + ((track_h - thumb_h) * frac).round() as i32;
        Some(RectI32::new(
            width - border - LayoutMetrics::SCROLLBAR_W - 2,
            thumb_y,
            LayoutMetrics::SCROLLBAR_W,
            thumb_h.round() as i32,
        ))
    } else {
        None
    };

    DrawerLayout {
        window_size: (width.max(1) as u32, popup_h.max(1) as u32),
        mode: DrawerMode::Grid,
        viewport_rect,
        grid_cols: cols,
        grid_total_rows: total_rows_usize,
        grid_visible_rows: visible_rows,
        grid_scroll_row: scroll_row,
        grid_cells,
        grid_empty_rect,
        toolbar_divider_y,
        toolbar_rect,
        header_rect: None,
        filter_rect: None,
        add_custom_btn_rect: None,
        add_form: None,
        section_headers: Vec::new(),
        rows: Vec::new(),
        no_matches_rect: None,
        clear_filter_rect: None,
        footer_rect: None,
        done_btn_rect: None,
        summary_text: String::new(),
        clamped_scroll_y: 0.0,
        max_scroll_y: 0.0,
        scrollbar_thumb,
        native_slots,
        hit_regions,
    }
}

fn matches_filter(item: &UiItem, filter_lower: &str) -> bool {
    if filter_lower.is_empty() {
        return true;
    }
    item.name.to_ascii_lowercase().contains(filter_lower)
        || item.key.as_str().contains(filter_lower)
}

#[allow(clippy::too_many_lines)]
fn layout_drawer_customize(
    snapshot: &UiSnapshot,
    metrics: &LayoutMetrics,
    available_size: (i32, i32),
) -> DrawerLayout {
    let border = LayoutMetrics::HAIRLINE;
    let width = LayoutMetrics::CUSTOMIZE_WIDTH
        .min(available_size.0.max(240))
        .max(240);
    let inner_w = width - 2 * border;
    let pad_x = LayoutMetrics::CUSTOMIZE_PAD_X;
    let pad_y = LayoutMetrics::CUSTOMIZE_PAD_Y;

    let header_h = LayoutMetrics::CUSTOMIZE_HEADER_H;
    let footer_h = LayoutMetrics::CUSTOMIZE_FOOTER_H;
    let max_h = metrics.drawer_max_height.min(available_size.1.max(200));

    let header_rect = RectI32::new(border, border, inner_w, header_h);
    let custom_btn_w = 76;
    let filter_gap = 8;
    let filter_w = (inner_w - 2 * pad_x - filter_gap - custom_btn_w).max(80);
    let filter_rect = RectI32::new(
        header_rect.x + pad_x,
        header_rect.y + pad_y,
        filter_w,
        LayoutMetrics::BTN_H,
    );
    let add_custom_btn_rect = RectI32::new(
        filter_rect.right() + filter_gap,
        header_rect.y + pad_y,
        custom_btn_w,
        LayoutMetrics::BTN_H,
    );

    let viewport_y = header_rect.bottom() + border;
    let footer_divider_y = max_h - border - footer_h - border;
    let viewport_h = (footer_divider_y - viewport_y).max(60);
    let viewport_rect = RectI32::new(border, viewport_y, inner_w, viewport_h);
    let footer_rect = RectI32::new(border, footer_divider_y + border, inner_w, footer_h);
    let done_btn_rect = RectI32::new(
        footer_rect.right() - pad_x - LayoutMetrics::CUSTOM_BTN_W,
        footer_rect.y + (footer_h - LayoutMetrics::BTN_H) / 2,
        LayoutMetrics::CUSTOM_BTN_W,
        LayoutMetrics::BTN_H,
    );

    // Build virtual content coordinates relative to y = 0 inside scroll area.
    let filter_lower = snapshot.filter.trim().to_ascii_lowercase();
    let row_w = inner_w - 2 * pad_x;

    let mut content_y: i32 = 0;

    // Inline AddCustom form (`HANDOFF.md §5`) scrolls together with list when vertical space is tight.
    let raw_add_form = if snapshot.mode == DrawerMode::AddCustom {
        let form_top = content_y;
        let mut fy = form_top + pad_y;
        let name_label = RectI32::new(border + pad_x, fy, row_w, LayoutMetrics::CUSTOM_LABEL_H);
        fy = name_label.bottom() + LayoutMetrics::CUSTOM_LABEL_GAP;
        let name_input = RectI32::new(border + pad_x, fy, row_w, LayoutMetrics::CUSTOM_INPUT_H);
        fy = name_input.bottom() + LayoutMetrics::CUSTOM_FIELD_GAP;
        let cmd_label = RectI32::new(border + pad_x, fy, row_w, LayoutMetrics::CUSTOM_LABEL_H);
        fy = cmd_label.bottom() + LayoutMetrics::CUSTOM_LABEL_GAP;
        let cmd_input = RectI32::new(border + pad_x, fy, row_w, LayoutMetrics::CUSTOM_INPUT_H);
        fy = cmd_input.bottom() + LayoutMetrics::CUSTOM_FIELD_GAP;

        let error_rect = if snapshot.custom_error.is_some() {
            let r = RectI32::new(border + pad_x, fy, row_w, 16);
            fy = r.bottom() + 6;
            Some(r)
        } else {
            None
        };

        let add_btn = RectI32::new(
            border + pad_x + row_w - LayoutMetrics::CUSTOM_BTN_W,
            fy,
            LayoutMetrics::CUSTOM_BTN_W,
            LayoutMetrics::BTN_H,
        );
        let cancel_btn = RectI32::new(
            add_btn.x - 8 - LayoutMetrics::CUSTOM_BTN_W,
            fy,
            LayoutMetrics::CUSTOM_BTN_W,
            LayoutMetrics::BTN_H,
        );
        let form_bottom = add_btn.bottom() + pad_y;
        let divider_y = form_bottom;
        content_y = divider_y + border;

        let add_disabled =
            snapshot.custom_name.trim().is_empty() || snapshot.custom_command.trim().is_empty();

        Some(AddCustomFormLayout {
            container_rect: RectI32::new(border, form_top, inner_w, form_bottom - form_top),
            name_label_rect: name_label,
            name_input_rect: name_input,
            command_label_rect: cmd_label,
            command_input_rect: cmd_input,
            error_rect,
            cancel_btn_rect: cancel_btn,
            add_btn_rect: add_btn,
            add_disabled,
            divider_y,
        })
    } else {
        None
    };

    content_y += 6;

    let sections: [(CustomizeSectionKind, &str, &[UiItem]); 4] = [
        (
            CustomizeSectionKind::InDrawer,
            "IN DRAWER",
            &snapshot.drawer_items,
        ),
        (CustomizeSectionKind::OnBar, "ON BAR", &snapshot.strip_items),
        (
            CustomizeSectionKind::Hidden,
            "HIDDEN",
            &snapshot.hidden_items,
        ),
        (
            CustomizeSectionKind::Detected,
            "DETECTED · NOT RUNNING",
            &snapshot.detected_items,
        ),
    ];

    let mut raw_headers = Vec::new();
    let mut raw_rows = Vec::new();
    let mut any_section = false;

    for (kind, label, items) in sections {
        let filtered: Vec<(usize, &UiItem)> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches_filter(item, &filter_lower))
            .collect();
        if filtered.is_empty() {
            continue;
        }
        if any_section {
            content_y += LayoutMetrics::SECTION_GAP;
        }
        any_section = true;

        raw_headers.push(SectionHeaderLayout {
            kind,
            title: label.to_owned(),
            rect: RectI32::new(
                border + pad_x,
                content_y,
                row_w,
                LayoutMetrics::SECTION_HEADING_H,
            ),
        });
        content_y += LayoutMetrics::SECTION_HEADING_H;

        for (item_index, item) in filtered {
            // Remote XEmbed entries (embedded mode) live in the bar's own tray: nothing to move/hide.
            let manageable = !item.remote;
            let row_rect = RectI32::new(border + pad_x, content_y, row_w, LayoutMetrics::ROW_H);
            let icon_rect = RectI32::new(
                row_rect.x + LayoutMetrics::ROW_PAD_X,
                row_rect.y + (LayoutMetrics::ROW_H - LayoutMetrics::ROW_ICON) / 2,
                LayoutMetrics::ROW_ICON,
                LayoutMetrics::ROW_ICON,
            );
            let dot_rect = RectI32::new(
                icon_rect.right() + 3,
                row_rect.y + (LayoutMetrics::ROW_H - LayoutMetrics::DOT_DIAMETER) / 2,
                LayoutMetrics::DOT_DIAMETER,
                LayoutMetrics::DOT_DIAMETER,
            );

            let btn_y = row_rect.y + (LayoutMetrics::ROW_H - LayoutMetrics::BTN_H) / 2;
            let right_edge = row_rect.right() - LayoutMetrics::ROW_PAD_X;
            let mut buttons = Vec::new();

            match kind {
                CustomizeSectionKind::InDrawer => {
                    let is_stopped =
                        matches!(item.run_state, RunState::Stopped | RunState::Starting);
                    let move_rect = RectI32::new(
                        right_edge - LayoutMetrics::ICON_BTN_W,
                        btn_y,
                        LayoutMetrics::ICON_BTN_W,
                        LayoutMetrics::BTN_H,
                    );
                    let hide_rect = RectI32::new(
                        move_rect.x - LayoutMetrics::ACTION_GAP - LayoutMetrics::TEXT_BTN_W,
                        btn_y,
                        LayoutMetrics::TEXT_BTN_W,
                        LayoutMetrics::BTN_H,
                    );
                    buttons.push(RowButtonLayout {
                        rect: hide_rect,
                        target: HitTarget::HideApp(item.key.clone()),
                        label: Some("Hide"),
                        disabled: is_stopped,
                        is_danger_hover: false,
                    });
                    buttons.push(RowButtonLayout {
                        rect: move_rect,
                        target: HitTarget::RemoveApp(item.key.clone()),
                        label: None,
                        disabled: false,
                        // Danger tint ONLY for removing stopped pins (`HANDOFF.md §4`).
                        is_danger_hover: is_stopped,
                    });
                }
                CustomizeSectionKind::OnBar => {
                    let move_rect = RectI32::new(
                        right_edge - LayoutMetrics::ICON_BTN_W,
                        btn_y,
                        LayoutMetrics::ICON_BTN_W,
                        LayoutMetrics::BTN_H,
                    );
                    let hide_rect = RectI32::new(
                        move_rect.x - LayoutMetrics::ACTION_GAP - LayoutMetrics::TEXT_BTN_W,
                        btn_y,
                        LayoutMetrics::TEXT_BTN_W,
                        LayoutMetrics::BTN_H,
                    );
                    buttons.push(RowButtonLayout {
                        rect: hide_rect,
                        target: HitTarget::HideApp(item.key.clone()),
                        label: Some("Hide"),
                        disabled: false,
                        is_danger_hover: false,
                    });
                    buttons.push(RowButtonLayout {
                        rect: move_rect,
                        target: HitTarget::MoveToDrawer(item.key.clone()),
                        label: None,
                        disabled: false,
                        is_danger_hover: false,
                    });
                }
                CustomizeSectionKind::Hidden => {
                    let drawer_btn_w = 56;
                    let bar_btn_w = 42;
                    let drawer_rect = RectI32::new(
                        right_edge - drawer_btn_w,
                        btn_y,
                        drawer_btn_w,
                        LayoutMetrics::BTN_H,
                    );
                    let bar_rect = RectI32::new(
                        drawer_rect.x - LayoutMetrics::ACTION_GAP - bar_btn_w,
                        btn_y,
                        bar_btn_w,
                        LayoutMetrics::BTN_H,
                    );
                    buttons.push(RowButtonLayout {
                        rect: bar_rect,
                        target: HitTarget::MoveToBar(item.key.clone()),
                        label: Some("Bar"),
                        disabled: false,
                        is_danger_hover: false,
                    });
                    buttons.push(RowButtonLayout {
                        rect: drawer_rect,
                        target: HitTarget::MoveToDrawer(item.key.clone()),
                        label: Some("Drawer"),
                        disabled: false,
                        is_danger_hover: false,
                    });
                }
                CustomizeSectionKind::Detected => {
                    let add_rect = RectI32::new(
                        right_edge - LayoutMetrics::ICON_BTN_W,
                        btn_y,
                        LayoutMetrics::ICON_BTN_W,
                        LayoutMetrics::BTN_H,
                    );
                    buttons.push(RowButtonLayout {
                        rect: add_rect,
                        target: HitTarget::AddDetected(item.key.clone()),
                        label: None,
                        disabled: false,
                        is_danger_hover: false,
                    });
                }
            }

            if !manageable {
                buttons.clear();
            }

            let buttons_left = buttons.iter().map(|b| b.rect.x).min().unwrap_or(right_edge);
            let name_x = dot_rect.right() + 7;
            let name_rect = RectI32::new(
                name_x,
                row_rect.y + 4,
                (buttons_left - name_x - 6).max(20),
                LayoutMetrics::ROW_H - 8,
            );

            raw_rows.push(CustomizeRowLayout {
                kind,
                item_index,
                row_rect,
                icon_rect,
                dot_rect,
                name_rect,
                buttons,
            });
            content_y += LayoutMetrics::ROW_H;
        }
    }

    let (raw_no_matches, raw_clear_filter) = if any_section {
        content_y += 8;
        (None, None)
    } else {
        let msg = RectI32::new(border + pad_x, content_y + 12, row_w, 22);
        let clear = if filter_lower.is_empty() {
            None
        } else {
            let btn_w = 88;
            Some(RectI32::new(
                border + (inner_w - btn_w) / 2,
                msg.bottom() + 8,
                btn_w,
                LayoutMetrics::BTN_H,
            ))
        };
        content_y = clear.map_or(msg.bottom(), RectI32::bottom) + 12;
        (Some(msg), clear)
    };

    let max_scroll_y = ((content_y - viewport_h).max(0)) as f32;
    let clamped_scroll_y = snapshot.scroll_y.clamp(0.0, max_scroll_y);
    let dy = viewport_y - clamped_scroll_y.round() as i32;

    let shift = |r: RectI32| RectI32::new(r.x, r.y + dy, r.width, r.height);

    let add_form = raw_add_form.map(|f| AddCustomFormLayout {
        container_rect: shift(f.container_rect),
        name_label_rect: shift(f.name_label_rect),
        name_input_rect: shift(f.name_input_rect),
        command_label_rect: shift(f.command_label_rect),
        command_input_rect: shift(f.command_input_rect),
        error_rect: f.error_rect.map(shift),
        cancel_btn_rect: shift(f.cancel_btn_rect),
        add_btn_rect: shift(f.add_btn_rect),
        add_disabled: f.add_disabled,
        divider_y: f.divider_y + dy,
    });

    let section_headers: Vec<SectionHeaderLayout> = raw_headers
        .into_iter()
        .map(|h| SectionHeaderLayout {
            kind: h.kind,
            title: h.title,
            rect: shift(h.rect),
        })
        .collect();

    let rows: Vec<CustomizeRowLayout> = raw_rows
        .into_iter()
        .map(|r| CustomizeRowLayout {
            kind: r.kind,
            item_index: r.item_index,
            row_rect: shift(r.row_rect),
            icon_rect: shift(r.icon_rect),
            dot_rect: shift(r.dot_rect),
            name_rect: shift(r.name_rect),
            buttons: r
                .buttons
                .into_iter()
                .map(|b| RowButtonLayout {
                    rect: shift(b.rect),
                    ..b
                })
                .collect(),
        })
        .collect();

    let no_matches_rect = raw_no_matches.map(shift);
    let clear_filter_rect = raw_clear_filter.map(shift);

    // Hit precedence: fixed header/footer -> form controls -> row buttons (clipped to viewport).
    let mut hit_regions = Vec::new();
    hit_regions.push(HitRegion {
        rect: filter_rect,
        target: HitTarget::FilterInput,
        disabled: false,
    });
    hit_regions.push(HitRegion {
        rect: add_custom_btn_rect,
        target: HitTarget::OpenAddCustom,
        disabled: false,
    });
    hit_regions.push(HitRegion {
        rect: done_btn_rect,
        target: HitTarget::Done,
        disabled: false,
    });

    if let Some(form) = &add_form {
        for (rect, target, disabled) in [
            (form.name_input_rect, HitTarget::CustomNameInput, false),
            (
                form.command_input_rect,
                HitTarget::CustomCommandInput,
                false,
            ),
            (form.cancel_btn_rect, HitTarget::CustomCancel, false),
            (form.add_btn_rect, HitTarget::CustomAdd, form.add_disabled),
        ] {
            if let Some(clipped) = rect.intersect(viewport_rect) {
                hit_regions.push(HitRegion {
                    rect: clipped,
                    target,
                    disabled,
                });
            }
        }
    }

    if let Some(clear_rect) = clear_filter_rect
        && let Some(clipped) = clear_rect.intersect(viewport_rect)
    {
        hit_regions.push(HitRegion {
            rect: clipped,
            target: HitTarget::ClearFilter,
            disabled: false,
        });
    }

    for row in &rows {
        for btn in &row.buttons {
            if let Some(clipped) = btn.rect.intersect(viewport_rect) {
                hit_regions.push(HitRegion {
                    rect: clipped,
                    target: btn.target.clone(),
                    disabled: btn.disabled,
                });
            }
        }
    }

    // Drawer XEmbed children are parked in Customize/AddCustom (`HANDOFF.md §0 & §9`).
    let native_slots: Vec<NativeSlot> = snapshot
        .drawer_items
        .iter()
        .filter(|item| item.protocol == ItemProtocol::XEmbed)
        .map(|item| NativeSlot {
            key: item.key.clone(),
            rect: RectI32::default(),
            visible: false,
        })
        .collect();

    let scrollbar_thumb = if max_scroll_y > 0.0 {
        let track_h = viewport_h as f32;
        let ratio = (track_h / (content_y.max(1) as f32)).clamp(0.08, 1.0);
        let thumb_h = (track_h * ratio).max(20.0);
        let frac = clamped_scroll_y / max_scroll_y;
        let thumb_y = viewport_y + ((track_h - thumb_h) * frac).round() as i32;
        Some(RectI32::new(
            width - border - LayoutMetrics::SCROLLBAR_W - 2,
            thumb_y,
            LayoutMetrics::SCROLLBAR_W,
            thumb_h.round() as i32,
        ))
    } else {
        None
    };

    let summary_text = format!(
        "{} in drawer · {} on bar",
        snapshot.drawer_items.len(),
        snapshot.strip_items.len()
    );

    DrawerLayout {
        window_size: (width as u32, max_h as u32),
        mode: snapshot.mode,
        viewport_rect,
        grid_cols: 0,
        grid_total_rows: 0,
        grid_visible_rows: 0,
        grid_scroll_row: 0,
        grid_cells: Vec::new(),
        grid_empty_rect: None,
        toolbar_divider_y: footer_divider_y,
        toolbar_rect: footer_rect,
        header_rect: Some(header_rect),
        filter_rect: Some(filter_rect),
        add_custom_btn_rect: Some(add_custom_btn_rect),
        add_form,
        section_headers,
        rows,
        no_matches_rect,
        clear_filter_rect,
        footer_rect: Some(footer_rect),
        done_btn_rect: Some(done_btn_rect),
        summary_text,
        clamped_scroll_y,
        max_scroll_y,
        scrollbar_thumb,
        native_slots,
        hit_regions,
    }
}

/// Layout Surface 3 (SNI Context Menu + open submenu chain) per `HANDOFF.md §6`.
#[must_use]
pub fn layout_menu_chain(
    tree: &MenuTree,
    cursor_global: (i32, i32),
    work_area: RectI32,
) -> Vec<MenuSurfaceLayout> {
    let mut surfaces = Vec::new();
    let root_surface = layout_single_menu(&tree.items, cursor_global, None, work_area);
    let mut current_items = &tree.items;
    let mut parent_surface = root_surface.clone();
    surfaces.push(root_surface);

    for &open_id in &tree.open_submenu_path {
        let Some(node) = current_items
            .iter()
            .find(|n| n.id == open_id && !n.children.is_empty())
        else {
            break;
        };
        let Some(row) = parent_surface.rows.iter().find(|r| r.node_id == open_id) else {
            break;
        };
        let parent_row_global = RectI32::new(
            parent_surface.global_pos.0,
            parent_surface.global_pos.1 + row.row_rect.y,
            parent_surface.window_size.0.cast_signed(),
            row.row_rect.height,
        );
        let child = layout_single_menu(
            &node.children,
            cursor_global,
            Some(parent_row_global),
            work_area,
        );
        parent_surface = child.clone();
        surfaces.push(child);
        current_items = &node.children;
    }

    surfaces
}

#[expect(
    clippy::too_many_lines,
    reason = "single cohesive menu surface layout calculation"
)]
fn layout_single_menu(
    nodes: &[MenuNode],
    cursor_global: (i32, i32),
    parent_row_global: Option<RectI32>,
    work_area: RectI32,
) -> MenuSurfaceLayout {
    let border = LayoutMetrics::HAIRLINE;
    let pad = LayoutMetrics::MENU_PAD;
    let inset = LayoutMetrics::MENU_ROW_INSET_X;
    let prefix_w = LayoutMetrics::MENU_PREFIX_W;
    let prefix_gap = LayoutMetrics::MENU_PREFIX_GAP;

    let has_toggles = nodes.iter().any(|n| n.toggle != MenuToggle::None);
    let has_icons = nodes.iter().any(|n| n.icon.is_some());
    let has_submenus = nodes.iter().any(|n| !n.children.is_empty());

    let prefix_cols = i32::from(has_toggles) + i32::from(has_icons);
    let left_prefix_total = if prefix_cols > 0 {
        prefix_cols * (prefix_w + prefix_gap)
    } else {
        0
    };
    let trailing_w = if has_submenus { 16 } else { 0 };

    // Estimate label width conservatively (~7.5px/char) clamped to [192, 320] & work area.
    let longest_chars = nodes
        .iter()
        .filter(|n| !n.separator)
        .map(|n| i32::try_from(n.label.chars().count()).unwrap_or(64))
        .max()
        .unwrap_or(8);
    let est_label_w = longest_chars * 8;
    let natural_w = 2 * border + 2 * pad + 2 * inset + left_prefix_total + est_label_w + trailing_w;
    let max_w = LayoutMetrics::MENU_MAX_W.min((work_area.width - 8).max(160));
    let min_w = LayoutMetrics::MENU_MIN_W.min(max_w);
    let width = natural_w.clamp(min_w, max_w);

    let mut y = border + pad;
    let mut rows = Vec::with_capacity(nodes.len());
    let mut hit_regions = Vec::new();
    let row_w = width - 2 * (border + pad);

    for node in nodes {
        if node.separator {
            let row_rect = RectI32::new(border + pad, y, row_w, LayoutMetrics::MENU_SEP_H);
            rows.push(MenuRowLayout {
                node_id: node.id,
                separator: true,
                enabled: false,
                has_submenu: false,
                toggle: MenuToggle::None,
                row_rect,
                toggle_rect: None,
                icon_rect: None,
                label_rect: RectI32::default(),
                arrow_rect: None,
            });
            y += LayoutMetrics::MENU_SEP_H;
            continue;
        }

        let row_rect = RectI32::new(border + pad, y, row_w, LayoutMetrics::MENU_ROW_H);
        let mut cx = row_rect.x + inset;
        let toggle_rect = if has_toggles {
            let r = RectI32::new(
                cx,
                row_rect.y + (LayoutMetrics::MENU_ROW_H - 16) / 2,
                16,
                16,
            );
            cx += prefix_w + prefix_gap;
            Some(r)
        } else {
            None
        };
        let icon_rect = if has_icons {
            let r = RectI32::new(
                cx,
                row_rect.y + (LayoutMetrics::MENU_ROW_H - 16) / 2,
                16,
                16,
            );
            cx += prefix_w + prefix_gap;
            Some(r)
        } else {
            None
        };
        let has_submenu = !node.children.is_empty();
        let arrow_rect = if has_submenu {
            Some(RectI32::new(
                row_rect.right() - inset - 10,
                row_rect.y + (LayoutMetrics::MENU_ROW_H - 10) / 2,
                10,
                10,
            ))
        } else {
            None
        };
        let label_right = if has_submenus {
            row_rect.right() - inset - trailing_w
        } else {
            row_rect.right() - inset
        };
        let label_rect = RectI32::new(
            cx,
            row_rect.y + 4,
            (label_right - cx).max(16),
            LayoutMetrics::MENU_ROW_H - 8,
        );

        rows.push(MenuRowLayout {
            node_id: node.id,
            separator: false,
            enabled: node.enabled,
            has_submenu,
            toggle: node.toggle,
            row_rect,
            toggle_rect,
            icon_rect,
            label_rect,
            arrow_rect,
        });

        hit_regions.push(HitRegion {
            rect: row_rect,
            target: HitTarget::MenuItem {
                id: node.id,
                has_submenu,
            },
            disabled: !node.enabled,
        });

        y += LayoutMetrics::MENU_ROW_H;
    }

    let height = (y + pad + border)
        .min(420)
        .min((work_area.height - 8).max(40));
    let global_pos = if let Some(parent_row) = parent_row_global {
        let gap = LayoutMetrics::MENU_SUBMENU_GAP;
        let margin = LayoutMetrics::MONITOR_MARGIN;
        let right_x = parent_row.right() + gap;
        let left_x = parent_row.x - gap - width;
        let x = if right_x + width <= work_area.right() - margin {
            right_x
        } else {
            left_x.max(work_area.x + margin)
        };
        let y = parent_row.y.clamp(
            work_area.y + margin,
            (work_area.bottom() - margin - height).max(work_area.y + margin),
        );
        (x, y)
    } else {
        clamp_popup_position(
            cursor_global.0 + 2,
            cursor_global.1 + 2,
            width,
            height,
            work_area,
        )
    };

    MenuSurfaceLayout {
        window_size: (width.max(1) as u32, height.max(1) as u32),
        global_pos,
        rows,
        hit_regions,
    }
}

/// Anchor Surface 2 (Overflow Drawer) to the Strip toggle button (`HANDOFF.md §8`).
///
/// Handles multi-monitor setups including negative desktop coordinates.
#[must_use]
pub fn anchor_drawer_to_toggle(
    toggle_global: RectI32,
    popup_size: (u32, u32),
    bar_edge: Edge,
    work_area: RectI32,
    metrics: &LayoutMetrics,
) -> RectI32 {
    let w = popup_size.0.cast_signed();
    let h = popup_size.1.cast_signed();
    let margin = LayoutMetrics::MONITOR_MARGIN;
    let gap = LayoutMetrics::ANCHOR_GAP;

    let toggle_center_x = toggle_global.x + toggle_global.width / 2;
    let preferred_x = toggle_center_x
        - LayoutMetrics::HAIRLINE
        - LayoutMetrics::GRID_PADDING
        - metrics.cell_size / 2;

    let min_x = work_area.x + margin;
    let max_x = (work_area.right() - margin - w).max(min_x);
    let x = preferred_x.clamp(min_x, max_x);

    let above_y = toggle_global.y - gap - h;
    let below_y = toggle_global.bottom() + gap;
    let space_above = toggle_global.y - gap - (work_area.y + margin);
    let space_below = (work_area.bottom() - margin) - (toggle_global.bottom() + gap);

    let preferred_y = match bar_edge {
        Edge::Top => {
            if space_below >= h || space_below >= space_above {
                below_y
            } else {
                above_y
            }
        }
        Edge::Bottom => {
            if space_above >= h || space_above >= space_below {
                above_y
            } else {
                below_y
            }
        }
    };

    let min_y = work_area.y + margin;
    let max_y = (work_area.bottom() - margin - h).max(min_y);
    let y = preferred_y.clamp(min_y, max_y);

    RectI32::new(x, y, w, h)
}

/// Clamp a popup `(x, y, w, h)` cleanly inside `monitor` bounds (with 4px margin).
#[must_use]
pub fn clamp_popup_position(
    anchor_x: i32,
    anchor_y: i32,
    width: i32,
    height: i32,
    monitor: RectI32,
) -> (i32, i32) {
    let margin = LayoutMetrics::MONITOR_MARGIN;
    let min_x = monitor.x + margin;
    let max_x = (monitor.right() - margin - width).max(min_x);
    let min_y = monitor.y + margin;
    let max_y = (monitor.bottom() - margin - height).max(min_y);
    (anchor_x.clamp(min_x, max_x), anchor_y.clamp(min_y, max_y))
}

/// Pure pointer hit-test over ordered hit regions (first non-disabled match wins).
#[must_use]
pub fn hit_test(regions: &[HitRegion], px: i32, py: i32) -> Option<&HitTarget> {
    regions
        .iter()
        .find(|r| !r.disabled && r.rect.contains(px, py))
        .map(|r| &r.target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AppKey, Visibility};
    use crate::ui::contract::{IconSource, Theme};

    fn make_item(id: &str, vis: Visibility, protocol: ItemProtocol, run_state: RunState) -> UiItem {
        UiItem {
            key: AppKey::try_new(id).unwrap(),
            name: id.to_owned(),
            tooltip: None,
            visibility: vis,
            run_state,
            icon: if protocol == ItemProtocol::XEmbed {
                IconSource::XEmbedSlot
            } else {
                IconSource::FallbackGlyph
            },
            protocol,
            launch_error: None,
            disabled: false,
            remote: false,
        }
    }

    #[test]
    fn strip_widths_match_handoff_formula_across_counts_and_heights() {
        let metrics = LayoutMetrics::default(); // h = 26
        for (n, expected_w) in [(0, 28u32), (1, 54), (2, 80), (3, 106), (4, 132), (8, 236)] {
            let items: Vec<UiItem> = (0..n)
                .map(|i| {
                    make_item(
                        &format!("app{i}"),
                        Visibility::Visible,
                        ItemProtocol::XEmbed,
                        RunState::Active,
                    )
                })
                .collect();
            let out = layout_strip(&items, true, false, &metrics);
            assert_eq!(out.window_size, (expected_w, 26), "n={n}");
            assert_eq!(out.native_slots.len(), n);
            for pair in out.native_slots.windows(2) {
                assert!(
                    pair[0].rect.right() <= pair[1].rect.x,
                    "slots must not overlap"
                );
            }
        }
    }

    #[test]
    fn grid_geometry_matches_handoff_heights_and_enforces_xembed_disjoint_indicator() {
        let metrics = LayoutMetrics::default();
        for (count, expected_h) in [
            (0, 91u32),
            (1, 91),
            (4, 91),
            (5, 131),
            (8, 131),
            (36, 411),
            (37, 420),
        ] {
            let mut snap = UiSnapshot::empty_for_mode(DrawerMode::Grid, Theme::default());
            snap.drawer_items = (0..count)
                .map(|i| {
                    make_item(
                        &format!("a{i}"),
                        Visibility::Collapsed,
                        ItemProtocol::XEmbed,
                        RunState::Active,
                    )
                })
                .collect();
            let out = layout_drawer(&snap, &metrics, (1920, 1080));
            assert_eq!(out.window_size.0, 174, "count={count}");
            assert_eq!(out.window_size.1, expected_h, "count={count}");
            for cell in &out.grid_cells {
                assert!(
                    !cell.icon_rect.intersects(cell.indicator_rect),
                    "indicator must never overlap XEmbed slot"
                );
                assert!(
                    out.viewport_rect.contains_rect(cell.icon_rect),
                    "visible native slot must remain inside viewport"
                );
            }
            if count == 37 {
                assert_eq!(out.grid_visible_rows, 9);
                let visible_native = out.native_slots.iter().filter(|s| s.visible).count();
                let parked_native = out.native_slots.iter().filter(|s| !s.visible).count();
                assert_eq!(visible_native, 36);
                assert_eq!(parked_native, 1);
            }
        }
    }

    #[test]
    fn customize_mode_parks_all_xembed_children_and_enforces_disabled_hide_on_stopped() {
        let metrics = LayoutMetrics::default();
        let mut snap = UiSnapshot::empty_for_mode(DrawerMode::Customize, Theme::default());
        snap.drawer_items = vec![
            make_item(
                "copyq",
                Visibility::Collapsed,
                ItemProtocol::XEmbed,
                RunState::Active,
            ),
            make_item(
                "discord",
                Visibility::Collapsed,
                ItemProtocol::LauncherOnly,
                RunState::Stopped,
            ),
        ];
        snap.scroll_y = 99_999.0;
        let out = layout_drawer(&snap, &metrics, (1920, 1080));
        assert_eq!(out.window_size, (360, 420));
        assert!(out.native_slots.iter().all(|s| !s.visible));
        assert!(out.clamped_scroll_y <= out.max_scroll_y);
        // Stopped item's Hide button must be disabled and its Remove button danger-hover.
        let discord_row = &out.rows[1];
        assert!(discord_row.buttons[0].disabled);
        assert!(discord_row.buttons[1].is_danger_hover);
        assert!(!out.rows[0].buttons[1].is_danger_hover);
    }

    #[test]
    fn anchor_handles_negative_multimonitor_coordinates() {
        let metrics = LayoutMetrics::default();
        let left_monitor = RectI32::new(-1920, 0, 1920, 1080);
        let toggle = RectI32::new(-100, 0, 24, 24);
        let rect = anchor_drawer_to_toggle(toggle, (360, 420), Edge::Top, left_monitor, &metrics);
        assert!(
            left_monitor.contains_rect(rect),
            "anchored rect {rect:?} must stay in monitor"
        );
        assert_eq!(rect.y, toggle.bottom() + LayoutMetrics::ANCHOR_GAP);
    }

    #[test]
    fn embedded_icon_layout_covers_surface_and_reports_toggle() {
        let out = layout_embedded_icon(24, true, false);
        assert_eq!(out.window_size, (24, 24));
        assert_eq!(out.toggle_rect, RectI32::new(0, 0, 24, 24));
        assert!(out.toggle_dot_rect.is_some(), "existence dot at 24px");
        assert!(
            out.native_slots.is_empty(),
            "embedded mode hosts no children"
        );

        let small = layout_embedded_icon(16, true, false);
        assert!(
            small.toggle_dot_rect.is_none(),
            "existence dot omitted below 20px"
        );
        assert!(
            layout_embedded_icon(16, false, true)
                .toggle_dot_rect
                .is_some(),
            "attention dot kept even at 16px"
        );
        assert!(
            layout_embedded_icon(16, false, false)
                .toggle_dot_rect
                .is_none()
        );
    }
}
