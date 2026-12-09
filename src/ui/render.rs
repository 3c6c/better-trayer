//! Pure CPU 2D software renderer using `tiny-skia` and `cosmic-text` (`HANDOFF.md §1–§10`).
//!
//! Enforces `XEmbed` hole-punching: live `XEmbed` inner slots are never painted over.

use cosmic_text::{
    Attrs, Buffer, Color as TextColor, Family, FontSystem, Metrics, Shaping, SwashCache, Weight,
};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::config::{Color, Edge};
use crate::model::RunState;
use crate::ui::contract::{
    CustomizeSectionKind, DrawerMode, FocusTarget, HitTarget, IconSource, LayoutMetrics,
    MenuToggle, MenuTree, RectI32, Theme, UiSnapshot,
};
use crate::ui::icons_vec::{VectorIcon, draw_vector_icon, to_skia_color};
use crate::ui::layout::{DrawerLayout, MenuSurfaceLayout, StripLayout};

/// Stateful software renderer caching `cosmic-text` fonts and glyph rasterization.
pub struct Renderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    #[must_use]
    pub fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
        }
    }

    /// Render Surface 1 (Tray Strip).
    ///
    /// The strip canvas stays fully transparent outside interactive cells so it never paints an
    /// opaque block over the bar behind it (`HANDOFF.md §2`: no permanent outer border; hover/open
    /// fills are the only backgrounds).
    #[must_use]
    pub fn render_strip(
        &mut self,
        snapshot: &UiSnapshot,
        layout: &StripLayout,
        metrics: &LayoutMetrics,
    ) -> Pixmap {
        let mut pixmap = new_pixmap(layout.window_size);
        let p = &snapshot.theme.palette;

        // Toggle cell
        let toggle_hovered = snapshot.hovered == Some(HitTarget::DrawerToggle);
        let toggle_pressed = snapshot.pressed == Some(HitTarget::DrawerToggle);
        let toggle_bg = if snapshot.drawer_open {
            if toggle_hovered {
                p.accent_bright
            } else {
                p.accent
            }
        } else if toggle_pressed {
            snapshot.theme.pressed()
        } else if toggle_hovered {
            snapshot.theme.hover()
        } else {
            p.bg
        };
        if toggle_bg != p.bg {
            fill_rounded_rect(
                &mut pixmap,
                layout.toggle_rect,
                LayoutMetrics::STRIP_CELL_RADIUS,
                toggle_bg,
            );
        }

        let glyph_color = if snapshot.drawer_open {
            p.on_accent
        } else if !snapshot.has_collapsed_items() {
            p.muted
        } else {
            p.fg
        };
        let chevron = match (metrics.bar_edge, snapshot.drawer_open) {
            (Edge::Top, false) | (Edge::Bottom, true) => VectorIcon::ChevronDown,
            (Edge::Top, true) | (Edge::Bottom, false) => VectorIcon::ChevronUp,
        };
        let glyph_sz = (layout.toggle_rect.width.min(16) as f32 * 0.65).clamp(10.0, 14.0);
        let gx = layout.toggle_rect.x as f32 + (layout.toggle_rect.width as f32 - glyph_sz) * 0.5;
        let gy = layout.toggle_rect.y as f32 + (layout.toggle_rect.height as f32 - glyph_sz) * 0.5;
        draw_vector_icon(
            &mut pixmap,
            chevron,
            gx,
            gy,
            glyph_sz,
            glyph_color,
            toggle_bg,
        );

        if let Some(dot_rect) = layout.toggle_dot_rect {
            let dot_color = if snapshot.has_collapsed_attention() {
                p.yellow
            } else if snapshot.drawer_open {
                p.on_accent
            } else {
                p.accent
            };
            draw_circle_dot(&mut pixmap, dot_rect, dot_color, false);
        }

        // Visible items (SNI rendered here; XEmbed inner slot left untouched!)
        for cell in &layout.item_cells {
            let Some(item) = snapshot.strip_items.get(cell.item_index) else {
                continue;
            };
            let target = HitTarget::AppCell(item.key.clone());
            let cell_bg = if snapshot.pressed.as_ref() == Some(&target) {
                Some(snapshot.theme.pressed())
            } else if snapshot.hovered.as_ref() == Some(&target) {
                Some(snapshot.theme.hover())
            } else {
                None
            };
            if let Some(bg) = cell_bg {
                fill_rounded_rect(
                    &mut pixmap,
                    cell.cell_rect,
                    LayoutMetrics::STRIP_CELL_RADIUS,
                    bg,
                );
            }
            if !matches!(item.icon, IconSource::XEmbedSlot) {
                draw_item_icon(
                    &mut pixmap,
                    &item.icon,
                    cell.icon_rect,
                    1.0,
                    p.fg,
                    cell_bg.unwrap_or(p.bg),
                );
            }
        }

        pixmap
    }

    /// Render Surface 2 (Overflow Drawer: Grid, Customize, or `AddCustom`).
    #[must_use]
    pub fn render_drawer(
        &mut self,
        snapshot: &UiSnapshot,
        layout: &DrawerLayout,
        metrics: &LayoutMetrics,
    ) -> Pixmap {
        let mut pixmap = new_pixmap(layout.window_size);
        let p = &snapshot.theme.palette;
        let full = RectI32::new(
            0,
            0,
            layout.window_size.0.cast_signed(),
            layout.window_size.1.cast_signed(),
        );

        fill_rounded_rect(&mut pixmap, full, LayoutMetrics::POPUP_RADIUS, p.bg);

        match layout.mode {
            DrawerMode::Grid => self.paint_grid(&mut pixmap, snapshot, layout, metrics),
            DrawerMode::Customize | DrawerMode::AddCustom => {
                self.paint_customize(&mut pixmap, snapshot, layout, metrics);
            }
        }

        // 1px outer popup border drawn last so edges stay razor-sharp.
        stroke_rounded_rect(
            &mut pixmap,
            full,
            LayoutMetrics::POPUP_RADIUS,
            p.border,
            1.0,
        );
        pixmap
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single cohesive grid surface paint pass"
    )]
    fn paint_grid(
        &mut self,
        pixmap: &mut Pixmap,
        snapshot: &UiSnapshot,
        layout: &DrawerLayout,
        metrics: &LayoutMetrics,
    ) {
        let p = &snapshot.theme.palette;

        if let Some(empty_rect) = layout.grid_empty_rect {
            self.draw_text(
                pixmap,
                "No collapsed icons",
                empty_rect,
                11.0,
                Weight::NORMAL,
                snapshot.theme.secondary_text(),
                TextAlign::Center,
                &metrics.font_family,
                Some(empty_rect),
            );
        }

        for cell in &layout.grid_cells {
            let Some(item) = snapshot.drawer_items.get(cell.item_index) else {
                continue;
            };
            let hit = HitTarget::AppCell(item.key.clone());
            let focused = snapshot.focused == Some(FocusTarget::AppCell(item.key.clone()));
            let cell_bg = if snapshot.pressed.as_ref() == Some(&hit) {
                snapshot.theme.pressed()
            } else if snapshot.hovered.as_ref() == Some(&hit) {
                snapshot.theme.hover()
            } else {
                p.bg
            };
            if cell_bg != p.bg {
                fill_rounded_rect(
                    pixmap,
                    cell.cell_rect,
                    LayoutMetrics::GRID_CELL_RADIUS,
                    cell_bg,
                );
            }
            if focused {
                stroke_rounded_rect(
                    pixmap,
                    cell.cell_rect,
                    LayoutMetrics::GRID_CELL_RADIUS,
                    p.accent,
                    1.0,
                );
            }

            // Icon (XEmbed slot strictly untouched; raster respects alpha states).
            let alpha = if item.disabled {
                0.30
            } else {
                match item.run_state {
                    RunState::Stopped => 0.45,
                    RunState::Starting => 0.65,
                    RunState::Active | RunState::NeedsAttention => 1.0,
                }
            };
            if !matches!(item.icon, IconSource::XEmbedSlot) {
                draw_item_icon(pixmap, &item.icon, cell.icon_rect, alpha, p.fg, cell_bg);
            }

            // Indicator strictly OUTSIDE icon_rect (`HANDOFF.md §3`).
            match item.run_state {
                RunState::Stopped => draw_circle_dot(pixmap, cell.indicator_rect, p.muted, true),
                RunState::Starting => draw_circle_dot(pixmap, cell.indicator_rect, p.yellow, false),
                RunState::NeedsAttention => draw_diamond(pixmap, cell.indicator_rect, p.yellow),
                RunState::Active => {}
            }
        }

        if let Some(thumb) = layout.scrollbar_thumb {
            fill_rounded_rect(pixmap, thumb, 1.5, p.border);
        }

        // Bottom Customize toolbar
        let w = layout.window_size.0.cast_signed();
        fill_rect(
            pixmap,
            RectI32::new(1, layout.toolbar_divider_y, (w - 2).max(0), 1),
            p.border,
        );
        let tb_hovered = snapshot.hovered == Some(HitTarget::Customize);
        let tb_pressed = snapshot.pressed == Some(HitTarget::Customize);
        let tb_bg = if tb_pressed {
            snapshot.theme.pressed()
        } else if tb_hovered {
            snapshot.theme.hover()
        } else {
            p.bg
        };
        if tb_bg != p.bg {
            fill_rect(pixmap, layout.toolbar_rect, tb_bg);
        }
        let ix = layout.toolbar_rect.x + LayoutMetrics::GRID_TOOLBAR_INSET_X;
        let iy = layout.toolbar_rect.y + (layout.toolbar_rect.height - 16) / 2;
        draw_vector_icon(
            pixmap,
            VectorIcon::Customize,
            ix as f32,
            iy as f32,
            16.0,
            p.fg,
            tb_bg,
        );
        let label_rect = RectI32::new(
            ix + 24,
            layout.toolbar_rect.y,
            (layout.toolbar_rect.width - 52).max(20),
            layout.toolbar_rect.height,
        );
        self.draw_text(
            pixmap,
            "Customize",
            label_rect,
            12.0,
            Weight::MEDIUM,
            p.fg,
            TextAlign::Left,
            &metrics.font_family,
            Some(layout.toolbar_rect),
        );
        draw_vector_icon(
            pixmap,
            VectorIcon::ChevronRight,
            (layout.toolbar_rect.right() - 20) as f32,
            (layout.toolbar_rect.y + (layout.toolbar_rect.height - 12) / 2) as f32,
            12.0,
            p.muted,
            tb_bg,
        );
    }

    #[allow(clippy::too_many_lines)]
    fn paint_customize(
        &mut self,
        pixmap: &mut Pixmap,
        snapshot: &UiSnapshot,
        layout: &DrawerLayout,
        metrics: &LayoutMetrics,
    ) {
        let p = &snapshot.theme.palette;
        let vp = layout.viewport_rect;

        // 1. Scrollable viewport content (clipped strictly to `vp`)
        if let Some(form) = &layout.add_form
            && form.container_rect.intersects(vp)
        {
            if let Some(clipped) = form.container_rect.intersect(vp) {
                fill_rect(pixmap, clipped, p.surface);
            }
            self.draw_text(
                pixmap,
                "Name",
                form.name_label_rect,
                10.0,
                Weight::MEDIUM,
                snapshot.theme.secondary_text(),
                TextAlign::Left,
                &metrics.font_family,
                Some(vp),
            );
            let name_focused = snapshot.focused == Some(FocusTarget::CustomNameInput);
            self.paint_input_box(
                pixmap,
                form.name_input_rect,
                &snapshot.custom_name,
                "Application name",
                name_focused,
                false,
                &snapshot.theme,
                &metrics.font_family,
                vp,
            );
            self.draw_text(
                pixmap,
                "Command",
                form.command_label_rect,
                10.0,
                Weight::MEDIUM,
                snapshot.theme.secondary_text(),
                TextAlign::Left,
                &metrics.font_family,
                Some(vp),
            );
            let cmd_focused = snapshot.focused == Some(FocusTarget::CustomCommandInput);
            self.paint_input_box(
                pixmap,
                form.command_input_rect,
                &snapshot.custom_command,
                "/home/felix/.cargo/bin/ktts daemon",
                cmd_focused,
                snapshot.custom_error.is_some(),
                &snapshot.theme,
                &metrics.font_family,
                vp,
            );
            if let (Some(err_rect), Some(err_text)) = (form.error_rect, &snapshot.custom_error) {
                self.draw_text(
                    pixmap,
                    err_text,
                    err_rect,
                    10.0,
                    Weight::MEDIUM,
                    p.red,
                    TextAlign::Left,
                    &metrics.font_family,
                    Some(vp),
                );
            }

            self.paint_button(
                pixmap,
                form.cancel_btn_rect,
                "Cancel",
                ButtonStyle::Ghost,
                ButtonState::from_snapshot(
                    snapshot,
                    &HitTarget::CustomCancel,
                    Some(&FocusTarget::CustomCancel),
                    false,
                ),
                &snapshot.theme,
                &metrics.font_family,
                Some(vp),
            );
            self.paint_button(
                pixmap,
                form.add_btn_rect,
                "Add",
                ButtonStyle::Primary,
                ButtonState::from_snapshot(
                    snapshot,
                    &HitTarget::CustomAdd,
                    Some(&FocusTarget::CustomAdd),
                    form.add_disabled,
                ),
                &snapshot.theme,
                &metrics.font_family,
                Some(vp),
            );
            if form.divider_y >= vp.y && form.divider_y < vp.bottom() {
                fill_rect(
                    pixmap,
                    RectI32::new(vp.x, form.divider_y, vp.width, 1),
                    p.border,
                );
            }
        }

        for header in &layout.section_headers {
            if !header.rect.intersects(vp) {
                continue;
            }
            self.draw_text(
                pixmap,
                &header.title,
                header.rect,
                10.0,
                Weight::MEDIUM,
                snapshot.theme.secondary_text(),
                TextAlign::Left,
                &metrics.font_family,
                Some(vp),
            );
        }

        for row in &layout.rows {
            if !row.row_rect.intersects(vp) {
                continue;
            }
            let item = match row.kind {
                CustomizeSectionKind::InDrawer => snapshot.drawer_items.get(row.item_index),
                CustomizeSectionKind::OnBar => snapshot.strip_items.get(row.item_index),
                CustomizeSectionKind::Hidden => snapshot.hidden_items.get(row.item_index),
                CustomizeSectionKind::Detected => snapshot.detected_items.get(row.item_index),
            };
            let Some(item) = item else { continue };

            let row_hovered = row
                .buttons
                .iter()
                .any(|b| snapshot.hovered.as_ref() == Some(&b.target));
            let row_bg = if row_hovered { p.surface } else { p.bg };
            if row_bg != p.bg
                && let Some(clipped) = row.row_rect.intersect(vp)
            {
                fill_rounded_rect(pixmap, clipped, LayoutMetrics::BUTTON_RADIUS, row_bg);
            }

            let is_stopped = item.run_state == RunState::Stopped;
            let icon_alpha = if is_stopped { 0.45 } else { 1.0 };
            if row.icon_rect.intersects(vp) {
                // In Customize mode all icons are raster/fallback (native drawer children are parked).
                let icon = match &item.icon {
                    IconSource::XEmbedSlot => &IconSource::FallbackGlyph,
                    other => other,
                };
                draw_item_icon(pixmap, icon, row.icon_rect, icon_alpha, p.fg, row_bg);
            }

            if row.dot_rect.intersects(vp) {
                match item.run_state {
                    RunState::Active => draw_circle_dot(pixmap, row.dot_rect, p.green, false),
                    RunState::NeedsAttention | RunState::Starting => {
                        draw_circle_dot(pixmap, row.dot_rect, p.yellow, false);
                    }
                    RunState::Stopped => draw_circle_dot(pixmap, row.dot_rect, p.muted, true),
                }
            }

            if is_stopped && row.kind == CustomizeSectionKind::InDrawer {
                let top_r =
                    RectI32::new(row.name_rect.x, row.row_rect.y + 3, row.name_rect.width, 16);
                let sub_r = RectI32::new(
                    row.name_rect.x,
                    row.row_rect.y + 19,
                    row.name_rect.width,
                    14,
                );
                self.draw_text(
                    pixmap,
                    &item.name,
                    top_r,
                    12.0,
                    Weight::MEDIUM,
                    snapshot.theme.secondary_text(),
                    TextAlign::Left,
                    &metrics.font_family,
                    Some(vp),
                );
                self.draw_text(
                    pixmap,
                    "Not running",
                    sub_r,
                    10.0,
                    Weight::NORMAL,
                    snapshot.theme.secondary_text(),
                    TextAlign::Left,
                    &metrics.font_family,
                    Some(vp),
                );
            } else {
                self.draw_text(
                    pixmap,
                    &item.name,
                    row.name_rect,
                    12.0,
                    Weight::MEDIUM,
                    p.fg,
                    TextAlign::Left,
                    &metrics.font_family,
                    Some(vp),
                );
            }

            for btn in &row.buttons {
                if !btn.rect.intersects(vp) {
                    continue;
                }
                let hovered = snapshot.hovered.as_ref() == Some(&btn.target);
                let pressed = snapshot.pressed.as_ref() == Some(&btn.target);
                let style = if btn.is_danger_hover {
                    ButtonStyle::DangerGhost
                } else {
                    ButtonStyle::Ghost
                };
                let btn_state = ButtonState {
                    pointer: PointerState::resolve(hovered, pressed, btn.disabled),
                    focused: false,
                };
                if let Some(label) = btn.label {
                    self.paint_button(
                        pixmap,
                        btn.rect,
                        label,
                        style,
                        btn_state,
                        &snapshot.theme,
                        &metrics.font_family,
                        Some(vp),
                    );
                } else {
                    let glyph = match &btn.target {
                        HitTarget::MoveToDrawer(_) => VectorIcon::ArrowDown,
                        HitTarget::AddDetected(_) => VectorIcon::Plus,
                        _ => VectorIcon::Close,
                    };
                    paint_icon_button(pixmap, btn.rect, glyph, style, btn_state, &snapshot.theme);
                }
            }
        }

        if let Some(no_matches) = layout.no_matches_rect {
            self.draw_text(
                pixmap,
                "No matching apps",
                no_matches,
                11.0,
                Weight::NORMAL,
                snapshot.theme.secondary_text(),
                TextAlign::Center,
                &metrics.font_family,
                Some(vp),
            );
        }
        if let Some(clear_rect) = layout.clear_filter_rect {
            self.paint_button(
                pixmap,
                clear_rect,
                "Clear filter",
                ButtonStyle::Ghost,
                ButtonState::from_snapshot(snapshot, &HitTarget::ClearFilter, None, false),
                &snapshot.theme,
                &metrics.font_family,
                Some(vp),
            );
        }

        if let Some(thumb) = layout.scrollbar_thumb {
            fill_rounded_rect(pixmap, thumb, 1.5, p.border);
        }

        // 2. Fixed Header (painted over viewport edge to prevent scroll bleed)
        if let Some(header_rect) = layout.header_rect {
            fill_rect(pixmap, header_rect, p.bg);
            fill_rect(
                pixmap,
                RectI32::new(header_rect.x, header_rect.bottom(), header_rect.width, 1),
                p.border,
            );
        }
        if let Some(filter_rect) = layout.filter_rect {
            let focused = snapshot.focused == Some(FocusTarget::FilterInput);
            let border_color = if focused { p.accent } else { p.border };
            fill_rounded_rect(pixmap, filter_rect, LayoutMetrics::INPUT_RADIUS, p.surface);
            stroke_rounded_rect(
                pixmap,
                filter_rect,
                LayoutMetrics::INPUT_RADIUS,
                border_color,
                1.0,
            );
            draw_vector_icon(
                pixmap,
                VectorIcon::Search,
                (filter_rect.x + 8) as f32,
                (filter_rect.y + (filter_rect.height - 14) / 2) as f32,
                14.0,
                p.muted,
                p.surface,
            );
            let text_rect = RectI32::new(
                filter_rect.x + 28,
                filter_rect.y,
                (filter_rect.width - 34).max(16),
                filter_rect.height,
            );
            let (txt, color) = if snapshot.filter.is_empty() {
                ("Filter apps...", snapshot.theme.secondary_text())
            } else {
                (snapshot.filter.as_str(), p.fg)
            };
            self.draw_text(
                pixmap,
                txt,
                text_rect,
                12.0,
                Weight::NORMAL,
                color,
                TextAlign::Left,
                &metrics.font_family,
                Some(filter_rect),
            );
        }
        if let Some(btn_rect) = layout.add_custom_btn_rect {
            self.paint_button(
                pixmap,
                btn_rect,
                "+ Custom",
                ButtonStyle::Outlined,
                ButtonState::from_snapshot(
                    snapshot,
                    &HitTarget::OpenAddCustom,
                    Some(&FocusTarget::OpenAddCustom),
                    false,
                ),
                &snapshot.theme,
                &metrics.font_family,
                None,
            );
        }

        // 3. Fixed Footer
        if let Some(footer_rect) = layout.footer_rect {
            fill_rect(pixmap, footer_rect, p.bg);
            fill_rect(
                pixmap,
                RectI32::new(footer_rect.x, footer_rect.y - 1, footer_rect.width, 1),
                p.border,
            );
            let summary_rect = RectI32::new(
                footer_rect.x + LayoutMetrics::CUSTOMIZE_PAD_X,
                footer_rect.y,
                (footer_rect.width - 90).max(40),
                footer_rect.height,
            );
            self.draw_text(
                pixmap,
                &layout.summary_text,
                summary_rect,
                10.0,
                Weight::NORMAL,
                snapshot.theme.secondary_text(),
                TextAlign::Left,
                &metrics.font_family,
                Some(footer_rect),
            );
        }
        if let Some(done_rect) = layout.done_btn_rect {
            self.paint_button(
                pixmap,
                done_rect,
                "Done",
                ButtonStyle::Primary,
                ButtonState::from_snapshot(
                    snapshot,
                    &HitTarget::Done,
                    Some(&FocusTarget::Done),
                    false,
                ),
                &snapshot.theme,
                &metrics.font_family,
                None,
            );
        }
    }

    /// Render one SNI Context Menu surface (`HANDOFF.md §6`).
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "single cohesive menu surface paint pass"
    )]
    pub fn render_menu(
        &mut self,
        tree: &MenuTree,
        surface_index: usize,
        layout: &MenuSurfaceLayout,
        snapshot: &UiSnapshot,
        font_family: &str,
    ) -> Pixmap {
        let hovered = snapshot.hovered.as_ref();
        let pressed = snapshot.pressed.as_ref();
        let theme = &snapshot.theme;
        let mut pixmap = new_pixmap(layout.window_size);
        let p = &theme.palette;
        let full = RectI32::new(
            0,
            0,
            layout.window_size.0.cast_signed(),
            layout.window_size.1.cast_signed(),
        );
        fill_rounded_rect(&mut pixmap, full, LayoutMetrics::MENU_RADIUS, p.bg);

        let nodes = menu_nodes_at_depth(tree, surface_index);

        for (idx, row) in layout.rows.iter().enumerate() {
            if row.separator {
                let sy = row.row_rect.y + row.row_rect.height / 2;
                fill_rect(
                    &mut pixmap,
                    RectI32::new(row.row_rect.x + 10, sy, (row.row_rect.width - 20).max(0), 1),
                    p.border,
                );
                continue;
            }

            let target = HitTarget::MenuItem {
                id: row.node_id,
                has_submenu: row.has_submenu,
            };
            let is_pressed = row.enabled && pressed == Some(&target);
            let is_hovered = row.enabled && hovered == Some(&target);
            let row_bg = if is_pressed {
                theme.pressed()
            } else if is_hovered {
                theme.hover()
            } else {
                p.bg
            };
            if row_bg != p.bg {
                fill_rounded_rect(
                    &mut pixmap,
                    row.row_rect,
                    LayoutMetrics::BUTTON_RADIUS,
                    row_bg,
                );
            }

            let text_color = if row.enabled { p.fg } else { p.muted };

            if let Some(tr) = row.toggle_rect {
                match row.toggle {
                    MenuToggle::Checkmark(true) => {
                        draw_vector_icon(
                            &mut pixmap,
                            VectorIcon::Check,
                            (tr.x + 2) as f32,
                            (tr.y + 2) as f32,
                            12.0,
                            if row.enabled { p.accent } else { p.muted },
                            row_bg,
                        );
                    }
                    MenuToggle::Checkmark(false) => {
                        let box_r = RectI32::new(tr.x + 2, tr.y + 2, 12, 12);
                        stroke_rounded_rect(&mut pixmap, box_r, 2.0, p.muted, 1.0);
                    }
                    MenuToggle::Radio(checked) => {
                        let icon = if checked {
                            VectorIcon::RadioChecked
                        } else {
                            VectorIcon::RadioUnchecked
                        };
                        let col = if checked && row.enabled {
                            p.accent
                        } else {
                            p.muted
                        };
                        draw_vector_icon(
                            &mut pixmap,
                            icon,
                            (tr.x + 2) as f32,
                            (tr.y + 2) as f32,
                            12.0,
                            col,
                            row_bg,
                        );
                    }
                    MenuToggle::None => {}
                }
            }

            if let (Some(ir), Some(node)) = (row.icon_rect, nodes.get(idx))
                && let Some(icon) = &node.icon
            {
                let alpha = if row.enabled { 1.0 } else { 0.30 };
                draw_item_icon(&mut pixmap, icon, ir, alpha, text_color, row_bg);
            }

            if let Some(node) = nodes.get(idx) {
                self.draw_text(
                    &mut pixmap,
                    &node.label,
                    row.label_rect,
                    12.0,
                    Weight::NORMAL,
                    text_color,
                    TextAlign::Left,
                    font_family,
                    Some(row.row_rect),
                );
            }

            if let Some(ar) = row.arrow_rect {
                draw_vector_icon(
                    &mut pixmap,
                    VectorIcon::ChevronRight,
                    ar.x as f32,
                    ar.y as f32,
                    10.0,
                    text_color,
                    row_bg,
                );
            }
        }

        stroke_rounded_rect(&mut pixmap, full, LayoutMetrics::MENU_RADIUS, p.border, 1.0);
        pixmap
    }

    /// Render a single-line tooltip surface (`HANDOFF.md §3`).
    #[must_use]
    pub fn render_tooltip(&mut self, text: &str, theme: &Theme, font_family: &str) -> Pixmap {
        let char_count = i32::try_from(text.chars().count()).unwrap_or(64);
        let est_w = (char_count * 7 + 2 * LayoutMetrics::TOOLTIP_PAD_X + 8).clamp(48, 320);
        let h = LayoutMetrics::TOOLTIP_H;
        let mut pixmap = new_pixmap((est_w as u32, h as u32));
        let full = RectI32::new(0, 0, est_w, h);
        fill_rounded_rect(
            &mut pixmap,
            full,
            LayoutMetrics::TOOLTIP_RADIUS,
            theme.palette.bg,
        );
        stroke_rounded_rect(
            &mut pixmap,
            full,
            LayoutMetrics::TOOLTIP_RADIUS,
            theme.palette.border,
            1.0,
        );
        let inner = RectI32::new(
            LayoutMetrics::TOOLTIP_PAD_X,
            0,
            (est_w - 2 * LayoutMetrics::TOOLTIP_PAD_X).max(12),
            h,
        );
        self.draw_text(
            &mut pixmap,
            text,
            inner,
            11.0,
            Weight::NORMAL,
            theme.palette.fg,
            TextAlign::Left,
            font_family,
            Some(inner),
        );
        pixmap
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_input_box(
        &mut self,
        pixmap: &mut Pixmap,
        rect: RectI32,
        value: &str,
        placeholder: &str,
        focused: bool,
        invalid: bool,
        theme: &Theme,
        font_family: &str,
        clip: RectI32,
    ) {
        if !rect.intersects(clip) {
            return;
        }
        let p = &theme.palette;
        let border = if invalid {
            p.red
        } else if focused {
            p.accent
        } else {
            p.border
        };
        fill_rounded_rect(pixmap, rect, LayoutMetrics::INPUT_RADIUS, p.bg);
        stroke_rounded_rect(pixmap, rect, LayoutMetrics::INPUT_RADIUS, border, 1.0);
        let inner = RectI32::new(rect.x + 8, rect.y, (rect.width - 16).max(10), rect.height);
        let (text, color) = if value.is_empty() {
            (placeholder, theme.secondary_text())
        } else {
            (value, p.fg)
        };
        let eff_clip = rect.intersect(clip).unwrap_or(rect);
        self.draw_text(
            pixmap,
            text,
            inner,
            12.0,
            Weight::NORMAL,
            color,
            TextAlign::Left,
            font_family,
            Some(eff_clip),
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal button painter bundling layout, style, and font context"
    )]
    fn paint_button(
        &mut self,
        pixmap: &mut Pixmap,
        rect: RectI32,
        label: &str,
        style: ButtonStyle,
        state: ButtonState,
        theme: &Theme,
        font_family: &str,
        clip: Option<RectI32>,
    ) {
        let (bg, border, fg) = button_colors(style, state, theme);
        if let Some(bg) = bg {
            fill_rounded_rect(pixmap, rect, LayoutMetrics::BUTTON_RADIUS, bg);
        }
        if let Some(border) = border {
            stroke_rounded_rect(pixmap, rect, LayoutMetrics::BUTTON_RADIUS, border, 1.0);
        }
        self.draw_text(
            pixmap,
            label,
            rect,
            11.0,
            Weight::MEDIUM,
            fg,
            TextAlign::Center,
            font_family,
            clip,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        rect: RectI32,
        font_size: f32,
        weight: Weight,
        color: Color,
        align: TextAlign,
        font_family: &str,
        clip: Option<RectI32>,
    ) {
        if text.is_empty() || rect.width <= 0 || rect.height <= 0 {
            return;
        }
        let line_height = (font_size * 1.35).ceil();
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(font_size, line_height));
        buffer.set_size(Some(rect.width as f32), Some(rect.height as f32));
        let family = if font_family.eq_ignore_ascii_case("sans-serif") || font_family.is_empty() {
            Family::SansSerif
        } else {
            Family::Name(font_family)
        };
        let attrs = Attrs::new().family(family).weight(weight);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let text_w: f32 = buffer.layout_runs().next().map_or(0.0, |run| run.line_w);
        let x_off = match align {
            TextAlign::Left => rect.x as f32,
            TextAlign::Center => rect.x as f32 + ((rect.width as f32 - text_w) * 0.5).max(0.0),
        };
        let y_off = rect.y as f32 + ((rect.height as f32 - line_height) * 0.5).max(0.0);

        let clip_rect = clip.unwrap_or(rect).intersect(rect);
        let Some(clip_rect) = clip_rect else {
            return;
        };

        let text_col = TextColor::rgba(color.r, color.g, color.b, color.a);
        let pw = pixmap.width().cast_signed();
        let ph = pixmap.height().cast_signed();
        let data = pixmap.data_mut();

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            text_col,
            |gx, gy, w, h, glyph_color| {
                let alpha = glyph_color.a();
                if alpha == 0 {
                    return;
                }
                let px = x_off.round() as i32 + gx;
                let py = y_off.round() as i32 + gy;
                for dy in 0..h.cast_signed() {
                    let y = py + dy;
                    if y < clip_rect.y || y >= clip_rect.bottom() || y < 0 || y >= ph {
                        continue;
                    }
                    for dx in 0..w.cast_signed() {
                        let x = px + dx;
                        if x < clip_rect.x || x >= clip_rect.right() || x < 0 || x >= pw {
                            continue;
                        }
                        blend_pixel_premul(
                            data,
                            (y * pw + x) as usize * 4,
                            glyph_color.r(),
                            glyph_color.g(),
                            glyph_color.b(),
                            alpha,
                        );
                    }
                }
            },
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextAlign {
    Left,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ButtonStyle {
    Ghost,
    Outlined,
    DangerGhost,
    Primary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointerState {
    Idle,
    Hovered,
    Pressed,
    Disabled,
}

impl PointerState {
    const fn resolve(hovered: bool, pressed: bool, disabled: bool) -> Self {
        if disabled {
            Self::Disabled
        } else if pressed {
            Self::Pressed
        } else if hovered {
            Self::Hovered
        } else {
            Self::Idle
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ButtonState {
    pointer: PointerState,
    focused: bool,
}

impl ButtonState {
    fn from_snapshot(
        snapshot: &UiSnapshot,
        target: &HitTarget,
        focus: Option<&FocusTarget>,
        disabled: bool,
    ) -> Self {
        Self {
            pointer: PointerState::resolve(
                snapshot.hovered.as_ref() == Some(target),
                snapshot.pressed.as_ref() == Some(target),
                disabled,
            ),
            focused: focus.is_some() && snapshot.focused.as_ref() == focus,
        }
    }
}

fn button_colors(
    style: ButtonStyle,
    state: ButtonState,
    theme: &Theme,
) -> (Option<Color>, Option<Color>, Color) {
    let p = &theme.palette;
    if state.pointer == PointerState::Disabled {
        return match style {
            ButtonStyle::Primary => (Some(p.surface), Some(p.border), p.muted),
            ButtonStyle::Ghost | ButtonStyle::Outlined | ButtonStyle::DangerGhost => {
                (None, None, p.muted)
            }
        };
    }
    let hovered = state.pointer == PointerState::Hovered;
    let pressed = state.pointer == PointerState::Pressed;
    let focus_border = if state.focused { Some(p.accent) } else { None };
    match style {
        ButtonStyle::Primary => {
            let bg = if pressed {
                p.accent
            } else if hovered {
                p.accent_bright
            } else {
                p.accent
            };
            (Some(bg), focus_border, p.on_accent)
        }
        ButtonStyle::Outlined => {
            let bg = if pressed {
                Some(theme.pressed())
            } else if hovered {
                Some(p.surface)
            } else {
                None
            };
            (bg, focus_border.or(Some(p.border)), p.fg)
        }
        ButtonStyle::Ghost => {
            let bg = if pressed {
                Some(theme.pressed())
            } else if hovered {
                Some(p.surface)
            } else {
                None
            };
            let border = if hovered || pressed {
                Some(p.border)
            } else {
                focus_border
            };
            let fg = if hovered || pressed {
                p.fg
            } else {
                theme.secondary_text()
            };
            (bg, border, fg)
        }
        ButtonStyle::DangerGhost => {
            let bg = if hovered || pressed {
                Some(theme.destructive_hover())
            } else {
                None
            };
            let border = if hovered || pressed {
                Some(p.red)
            } else {
                focus_border
            };
            let fg = if hovered || pressed { p.red } else { p.fg };
            (bg, border, fg)
        }
    }
}

fn paint_icon_button(
    pixmap: &mut Pixmap,
    rect: RectI32,
    glyph: VectorIcon,
    style: ButtonStyle,
    state: ButtonState,
    theme: &Theme,
) {
    let (bg, border, fg) = button_colors(style, state, theme);
    if let Some(bg_col) = bg {
        fill_rounded_rect(pixmap, rect, LayoutMetrics::BUTTON_RADIUS, bg_col);
    }
    if let Some(border_col) = border {
        stroke_rounded_rect(pixmap, rect, LayoutMetrics::BUTTON_RADIUS, border_col, 1.0);
    }
    let glyph_sz = 14.0;
    let gx = rect.x as f32 + (rect.width as f32 - glyph_sz) * 0.5;
    let gy = rect.y as f32 + (rect.height as f32 - glyph_sz) * 0.5;
    draw_vector_icon(
        pixmap,
        glyph,
        gx,
        gy,
        glyph_sz,
        fg,
        bg.unwrap_or(theme.palette.bg),
    );
}

fn menu_nodes_at_depth(tree: &MenuTree, depth: usize) -> &[crate::ui::contract::MenuNode] {
    let mut nodes = tree.items.as_slice();
    for &open_id in tree.open_submenu_path.iter().take(depth) {
        if let Some(node) = nodes.iter().find(|n| n.id == open_id) {
            nodes = node.children.as_slice();
        } else {
            return &[];
        }
    }
    nodes
}

fn new_pixmap(size: (u32, u32)) -> Pixmap {
    Pixmap::new(size.0.max(1), size.1.max(1)).expect("non-zero pixmap dimensions")
}

fn rounded_rect_path(rect: RectI32, radius: f32) -> Option<tiny_skia::Path> {
    let left = rect.x as f32;
    let top = rect.y as f32;
    let width = rect.width as f32;
    let height = rect.height as f32;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let rad = radius.min(width * 0.5).min(height * 0.5).max(0.0);
    if rad <= 0.1 {
        return Rect::from_xywh(left, top, width, height).map(PathBuilder::from_rect);
    }
    let ctrl = rad * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(left + rad, top);
    pb.line_to(left + width - rad, top);
    pb.cubic_to(
        left + width - rad + ctrl,
        top,
        left + width,
        top + rad - ctrl,
        left + width,
        top + rad,
    );
    pb.line_to(left + width, top + height - rad);
    pb.cubic_to(
        left + width,
        top + height - rad + ctrl,
        left + width - rad + ctrl,
        top + height,
        left + width - rad,
        top + height,
    );
    pb.line_to(left + rad, top + height);
    pb.cubic_to(
        left + rad - ctrl,
        top + height,
        left,
        top + height - rad + ctrl,
        left,
        top + height - rad,
    );
    pb.line_to(left, top + rad);
    pb.cubic_to(
        left,
        top + rad - ctrl,
        left + rad - ctrl,
        top,
        left + rad,
        top,
    );
    pb.close();
    pb.finish()
}

fn fill_rect(pixmap: &mut Pixmap, rect: RectI32, color: Color) {
    if let Some(r) = Rect::from_xywh(
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    ) {
        let mut paint = Paint {
            anti_alias: false,
            ..Paint::default()
        };
        paint.set_color(to_skia_color(color));
        pixmap.fill_rect(r, &paint, Transform::identity(), None);
    }
}

fn fill_rounded_rect(pixmap: &mut Pixmap, rect: RectI32, radius: f32, color: Color) {
    if let Some(path) = rounded_rect_path(rect, radius) {
        let mut paint = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        paint.set_color(to_skia_color(color));
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn stroke_rounded_rect(pixmap: &mut Pixmap, rect: RectI32, radius: f32, color: Color, width: f32) {
    let inset = RectI32::new(
        rect.x,
        rect.y,
        (rect.width - 1).max(1),
        (rect.height - 1).max(1),
    );
    if let Some(path) = rounded_rect_path(inset, radius) {
        let mut paint = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        paint.set_color(to_skia_color(color));
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &paint,
            &stroke,
            Transform::from_translate(0.5, 0.5),
            None,
        );
    }
}

fn draw_circle_dot(pixmap: &mut Pixmap, rect: RectI32, color: Color, hollow: bool) {
    let cx = rect.x as f32 + rect.width as f32 * 0.5;
    let cy = rect.y as f32 + rect.height as f32 * 0.5;
    let r = (rect.width.min(rect.height) as f32 * 0.5).max(1.0);
    let Some(path) = PathBuilder::from_circle(cx, cy, if hollow { (r - 0.5).max(0.8) } else { r })
    else {
        return;
    };
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(to_skia_color(color));
    if hollow {
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    } else {
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn draw_diamond(pixmap: &mut Pixmap, rect: RectI32, color: Color) {
    let cx = rect.x as f32 + rect.width as f32 * 0.5;
    let cy = rect.y as f32 + rect.height as f32 * 0.5;
    let rx = (rect.width as f32 * 0.55).max(1.5);
    let ry = (rect.height as f32 * 0.55).max(1.5);
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - ry);
    pb.line_to(cx + rx, cy);
    pb.line_to(cx, cy + ry);
    pb.line_to(cx - rx, cy);
    pb.close();
    if let Some(path) = pb.finish() {
        let mut paint = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        paint.set_color(to_skia_color(color));
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn draw_item_icon(
    pixmap: &mut Pixmap,
    icon: &IconSource,
    rect: RectI32,
    opacity: f32,
    fg: Color,
    bg: Color,
) {
    match icon {
        IconSource::Rgba {
            width,
            height,
            pixels,
        } if *width > 0
            && *height > 0
            && pixels.len() == (*width as usize) * (*height as usize) * 4 =>
        {
            blit_straight_rgba(pixmap, rect, *width, *height, pixels, opacity);
        }
        IconSource::FallbackGlyph | IconSource::Rgba { .. } => {
            let faded = Color::rgba(fg.r, fg.g, fg.b, (255.0 * opacity).round() as u8);
            draw_vector_icon(
                pixmap,
                VectorIcon::FallbackApp,
                rect.x as f32,
                rect.y as f32,
                rect.width.min(rect.height) as f32,
                faded,
                bg,
            );
        }
        IconSource::XEmbedSlot => {}
    }
}

/// Blit straight RGBA8888 pixels into premultiplied `Pixmap` with `opacity` (`0.0..=1.0`).
fn blit_straight_rgba(
    pixmap: &mut Pixmap,
    dest: RectI32,
    src_w: u32,
    src_h: u32,
    src: &[u8],
    opacity: f32,
) {
    let pw = pixmap.width().cast_signed();
    let ph = pixmap.height().cast_signed();
    let dst_data = pixmap.data_mut();
    let dw = dest.width.max(1);
    let dh = dest.height.max(1);

    for dy in 0..dh {
        let py = dest.y + dy;
        if py < 0 || py >= ph {
            continue;
        }
        let sy = ((dy as u32) * src_h / (dh as u32)).min(src_h - 1);
        for dx in 0..dw {
            let px = dest.x + dx;
            if px < 0 || px >= pw {
                continue;
            }
            let sx = ((dx as u32) * src_w / (dw as u32)).min(src_w - 1);
            let si = ((sy * src_w + sx) * 4) as usize;
            let a = (f32::from(src[si + 3]) * opacity).round().clamp(0.0, 255.0) as u8;
            if a == 0 {
                continue;
            }
            blend_pixel_premul(
                dst_data,
                ((py * pw + px) * 4) as usize,
                src[si],
                src[si + 1],
                src[si + 2],
                a,
            );
        }
    }
}

fn blend_pixel_premul(dst: &mut [u8], idx: usize, sr: u8, sg: u8, sb: u8, sa: u8) {
    let a = u16::from(sa);
    let inv = 255 - a;
    let pr = (u16::from(sr) * a + 127) / 255;
    let pg = (u16::from(sg) * a + 127) / 255;
    let pb = (u16::from(sb) * a + 127) / 255;

    dst[idx] = (pr + (u16::from(dst[idx]) * inv + 127) / 255).min(255) as u8;
    dst[idx + 1] = (pg + (u16::from(dst[idx + 1]) * inv + 127) / 255).min(255) as u8;
    dst[idx + 2] = (pb + (u16::from(dst[idx + 2]) * inv + 127) / 255).min(255) as u8;
    dst[idx + 3] = (a + (u16::from(dst[idx + 3]) * inv + 127) / 255).min(255) as u8;
}

/// Convert `tiny_skia::Pixmap` (premultiplied RGBA) to little-endian BGRA8888 (ARGB32 for X11/Wayland shm).
#[must_use]
pub fn pixmap_to_bgra(pixmap: &Pixmap) -> Vec<u8> {
    let src = pixmap.data();
    let mut out = vec![0u8; src.len()];
    let (src_chunks, _) = src.as_chunks::<4>();
    let (dst_chunks, _) = out.as_chunks_mut::<4>();
    for (s, d) in src_chunks.iter().zip(dst_chunks.iter_mut()) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AppKey, ItemProtocol, Visibility};
    use crate::ui::contract::{MenuNode, UiItem};
    use crate::ui::layout::{layout_drawer, layout_menu_chain, layout_strip};

    #[test]
    fn renders_strip_grid_customize_addcustom_menu_and_tooltip_cleanly() {
        let mut renderer = Renderer::new();
        let metrics = LayoutMetrics::default();
        let theme = Theme::default();

        let mut snap = UiSnapshot::empty_for_mode(DrawerMode::Grid, theme.clone());
        snap.drawer_items.push(UiItem {
            key: AppKey::try_new("copyq").unwrap(),
            name: "CopyQ".into(),
            tooltip: None,
            visibility: Visibility::Collapsed,
            run_state: RunState::Active,
            icon: IconSource::XEmbedSlot,
            protocol: ItemProtocol::XEmbed,
            launch_error: None,
            disabled: false,
            remote: false,
        });
        snap.drawer_items.push(UiItem {
            key: AppKey::try_new("ktts").unwrap(),
            name: "KTTS".into(),
            tooltip: None,
            visibility: Visibility::Collapsed,
            run_state: RunState::Stopped,
            icon: IconSource::FallbackGlyph,
            protocol: ItemProtocol::LauncherOnly,
            launch_error: None,
            disabled: false,
            remote: false,
        });

        let strip_l = layout_strip(&snap.strip_items, true, false, &metrics);
        let strip_px = renderer.render_strip(&snap, &strip_l, &metrics);
        assert_eq!(strip_px.width(), strip_l.window_size.0);

        let grid_l = layout_drawer(&snap, &metrics, (1920, 1080));
        let grid_px = renderer.render_drawer(&snap, &grid_l, &metrics);
        assert_eq!(grid_px.width(), 174);

        // XEmbed inner slot pixel stays pure bg (never overlaid).
        let xembed_slot = grid_l.native_slots[0].rect;
        let cx = (xembed_slot.x + xembed_slot.width / 2) as u32;
        let cy = (xembed_slot.y + xembed_slot.height / 2) as u32;
        let px = grid_px.pixel(cx, cy).unwrap();
        assert_eq!((px.red(), px.green(), px.blue()), (0x10, 0x10, 0x14));

        snap.mode = DrawerMode::Customize;
        let cust_l = layout_drawer(&snap, &metrics, (1920, 1080));
        let cust_px = renderer.render_drawer(&snap, &cust_l, &metrics);
        assert_eq!(cust_px.width(), 360);

        snap.mode = DrawerMode::AddCustom;
        let add_l = layout_drawer(&snap, &metrics, (1920, 1080));
        let add_px = renderer.render_drawer(&snap, &add_l, &metrics);
        assert_eq!(add_px.width(), 360);

        let menu = MenuTree {
            items: vec![MenuNode {
                id: 1,
                label: "Discoverable".into(),
                enabled: true,
                separator: false,
                toggle: MenuToggle::Checkmark(true),
                icon: None,
                children: vec![],
            }],
            open_submenu_path: vec![],
        };
        let surfaces = layout_menu_chain(&menu, (100, 100), RectI32::new(0, 0, 1920, 1080));
        let menu_px = renderer.render_menu(&menu, 0, &surfaces[0], &snap, "sans-serif");
        assert_eq!(menu_px.width(), surfaces[0].window_size.0);

        let tip_px = renderer.render_tooltip("KTTS · Starting…", &theme, "sans-serif");
        assert_eq!(tip_px.height(), LayoutMetrics::TOOLTIP_H as u32);
    }
}
