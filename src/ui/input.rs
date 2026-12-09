//! Pure input reducer mapping pointer, scroll, and keyboard events to [`UiAction`] (`HANDOFF.md §9, §11`).

use crate::model::{ItemProtocol, RunState, Visibility};
use crate::ui::contract::{
    DrawerMode, FocusTarget, HitRegion, HitTarget, LayoutMetrics, MouseButton, ScrollAxis,
    UiAction, UiSnapshot,
};
use crate::ui::layout::hit_test;

/// Platform-agnostic keyboard event delivered to the UI reducer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyInput {
    Escape,
    Enter,
    Space,
    Tab { shift: bool },
    Backspace,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    CtrlF,
    Char(char),
}

/// Pointer click coordinates and button passed into [`resolve_click`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerClick {
    pub x: i32,
    pub y: i32,
    pub global_x: i32,
    pub global_y: i32,
    pub button: MouseButton,
}

/// Resolve a completed click (press + release on the same target) into a [`UiAction`].
#[must_use]
pub fn resolve_click(
    snapshot: &UiSnapshot,
    regions: &[HitRegion],
    pressed_target: Option<&HitTarget>,
    click: PointerClick,
) -> Option<UiAction> {
    let target = hit_test(regions, click.x, click.y)?;
    if pressed_target != Some(target) {
        return None;
    }
    let button = click.button;

    match target {
        HitTarget::DrawerToggle if button == MouseButton::Left => Some(UiAction::ToggleDrawer),
        HitTarget::Customize | HitTarget::CustomCancel if button == MouseButton::Left => {
            Some(UiAction::SetMode(DrawerMode::Customize))
        }
        HitTarget::Done if button == MouseButton::Left => Some(UiAction::SetMode(DrawerMode::Grid)),
        HitTarget::OpenAddCustom if button == MouseButton::Left => {
            Some(UiAction::SetMode(DrawerMode::AddCustom))
        }
        HitTarget::ClearFilter if button == MouseButton::Left => {
            Some(UiAction::SetFilter(String::new()))
        }
        HitTarget::CustomAdd if button == MouseButton::Left => Some(UiAction::AddCustom {
            name: snapshot.custom_name.clone(),
            command: snapshot.custom_command.clone(),
        }),
        HitTarget::HideApp(key) if button == MouseButton::Left => Some(UiAction::SetVisibility {
            key: key.clone(),
            visibility: Visibility::Hidden,
        }),
        HitTarget::RemoveApp(key) if button == MouseButton::Left => {
            let is_running = snapshot.drawer_items.iter().any(|it| {
                &it.key == key
                    && matches!(it.run_state, RunState::Active | RunState::NeedsAttention)
            });
            if is_running {
                Some(UiAction::SetVisibility {
                    key: key.clone(),
                    visibility: Visibility::Visible,
                })
            } else {
                Some(UiAction::RemoveStopped(key.clone()))
            }
        }
        HitTarget::MoveToDrawer(key) if button == MouseButton::Left => {
            Some(UiAction::SetVisibility {
                key: key.clone(),
                visibility: Visibility::Collapsed,
            })
        }
        HitTarget::MoveToBar(key) if button == MouseButton::Left => Some(UiAction::SetVisibility {
            key: key.clone(),
            visibility: Visibility::Visible,
        }),
        HitTarget::AddDetected(key) if button == MouseButton::Left => {
            Some(UiAction::AddDetected(key.clone()))
        }
        HitTarget::MenuItem { id, has_submenu } if button == MouseButton::Left => {
            if *has_submenu {
                Some(UiAction::OpenSubmenu(*id))
            } else {
                Some(UiAction::SelectMenuItem(*id))
            }
        }
        HitTarget::AppCell(key) => {
            let item = snapshot
                .drawer_items
                .iter()
                .chain(snapshot.strip_items.iter())
                .find(|it| &it.key == key)?;
            if item.disabled {
                return None;
            }
            if item.remote && button == MouseButton::Left {
                // Live XEmbed app hosted by the external bar tray: forward the click.
                return Some(UiAction::ClickExternalXEmbed(key.clone()));
            }
            match item.protocol {
                ItemProtocol::XEmbed => None, // Native X11 child handles its own clicks directly.
                ItemProtocol::LauncherOnly => {
                    if button == MouseButton::Left && item.run_state == RunState::Stopped {
                        Some(UiAction::LaunchStopped(key.clone()))
                    } else {
                        None
                    }
                }
                ItemProtocol::Sni => {
                    if item.run_state == RunState::Stopped {
                        if button == MouseButton::Left {
                            Some(UiAction::LaunchStopped(key.clone()))
                        } else {
                            None
                        }
                    } else {
                        Some(UiAction::ActivateSni {
                            key: key.clone(),
                            button,
                            x: click.global_x,
                            y: click.global_y,
                        })
                    }
                }
            }
        }
        _ => None,
    }
}

/// Resolve a scroll wheel event on the Drawer or over an SNI icon.
#[must_use]
pub fn resolve_scroll(
    snapshot: &UiSnapshot,
    regions: &[HitRegion],
    x: i32,
    y: i32,
    delta_steps: i32,
    axis: ScrollAxis,
) -> Option<UiAction> {
    if delta_steps == 0 {
        return None;
    }
    if let Some(HitTarget::AppCell(key)) = hit_test(regions, x, y) {
        let is_live_sni = snapshot
            .strip_items
            .iter()
            .chain(snapshot.drawer_items.iter())
            .any(|it| {
                &it.key == key
                    && it.protocol == ItemProtocol::Sni
                    && matches!(it.run_state, RunState::Active | RunState::NeedsAttention)
            });
        if is_live_sni {
            return Some(UiAction::ScrollSni {
                key: key.clone(),
                delta: delta_steps,
                axis,
            });
        }
    }

    match snapshot.mode {
        DrawerMode::Grid => Some(UiAction::ScrollGridRows(delta_steps as isize)),
        DrawerMode::Customize | DrawerMode::AddCustom => Some(UiAction::Scroll(
            delta_steps as f32 * LayoutMetrics::SCROLL_STEP_PX,
        )),
    }
}

/// Handle keyboard input per `HANDOFF.md §11` precedence rules.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "single exhaustive keyboard dispatch table across drawer and menu modes"
)]
pub fn resolve_key(snapshot: &UiSnapshot, key: &KeyInput) -> Option<UiAction> {
    // Active SNI menu consumes Escape/navigation before drawer.
    if let Some(menu) = &snapshot.active_menu {
        return match key {
            KeyInput::Escape | KeyInput::ArrowLeft => {
                if menu.open_submenu_path.is_empty() {
                    Some(UiAction::CloseMenu)
                } else {
                    Some(UiAction::CloseSubmenu)
                }
            }
            _ => None,
        };
    }

    match key {
        KeyInput::Escape => match snapshot.mode {
            DrawerMode::AddCustom => Some(UiAction::SetMode(DrawerMode::Customize)),
            DrawerMode::Customize => {
                if snapshot.filter.is_empty() {
                    Some(UiAction::SetMode(DrawerMode::Grid))
                } else {
                    Some(UiAction::SetFilter(String::new()))
                }
            }
            DrawerMode::Grid => Some(UiAction::CloseDrawer),
        },
        KeyInput::CtrlF => Some(UiAction::SetMode(DrawerMode::Customize)),
        KeyInput::Enter => match snapshot.mode {
            DrawerMode::AddCustom => {
                if !snapshot.custom_name.trim().is_empty()
                    && !snapshot.custom_command.trim().is_empty()
                {
                    Some(UiAction::AddCustom {
                        name: snapshot.custom_name.clone(),
                        command: snapshot.custom_command.clone(),
                    })
                } else {
                    None
                }
            }
            DrawerMode::Grid => match &snapshot.focused {
                Some(FocusTarget::Customize) => Some(UiAction::SetMode(DrawerMode::Customize)),
                Some(FocusTarget::AppCell(app)) => {
                    let item = snapshot.drawer_items.iter().find(|it| &it.key == app)?;
                    if item.run_state == RunState::Stopped {
                        Some(UiAction::LaunchStopped(app.clone()))
                    } else if item.protocol == ItemProtocol::Sni {
                        Some(UiAction::ActivateSni {
                            key: app.clone(),
                            button: MouseButton::Left,
                            x: 0,
                            y: 0,
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            },
            DrawerMode::Customize => match &snapshot.focused {
                Some(FocusTarget::Done) => Some(UiAction::SetMode(DrawerMode::Grid)),
                Some(FocusTarget::OpenAddCustom) => Some(UiAction::SetMode(DrawerMode::AddCustom)),
                _ => None,
            },
        },
        KeyInput::Backspace => match snapshot.mode {
            DrawerMode::Customize => {
                let mut next = snapshot.filter.clone();
                next.pop();
                Some(UiAction::SetFilter(next))
            }
            DrawerMode::AddCustom => {
                if snapshot.focused == Some(FocusTarget::CustomCommandInput) {
                    let mut next = snapshot.custom_command.clone();
                    next.pop();
                    Some(UiAction::SetCustomCommand(next))
                } else {
                    let mut next = snapshot.custom_name.clone();
                    next.pop();
                    Some(UiAction::SetCustomName(next))
                }
            }
            DrawerMode::Grid => None,
        },
        KeyInput::Char(ch) if !ch.is_control() => match snapshot.mode {
            DrawerMode::Customize => {
                let mut next = snapshot.filter.clone();
                next.push(*ch);
                Some(UiAction::SetFilter(next))
            }
            DrawerMode::AddCustom => {
                if snapshot.focused == Some(FocusTarget::CustomCommandInput) {
                    let mut next = snapshot.custom_command.clone();
                    next.push(*ch);
                    Some(UiAction::SetCustomCommand(next))
                } else {
                    let mut next = snapshot.custom_name.clone();
                    next.push(*ch);
                    Some(UiAction::SetCustomName(next))
                }
            }
            DrawerMode::Grid => None,
        },
        KeyInput::PageUp => match snapshot.mode {
            DrawerMode::Grid => Some(UiAction::ScrollGridRows(-4)),
            DrawerMode::Customize | DrawerMode::AddCustom => Some(UiAction::Scroll(-288.0)),
        },
        KeyInput::PageDown => match snapshot.mode {
            DrawerMode::Grid => Some(UiAction::ScrollGridRows(4)),
            DrawerMode::Customize | DrawerMode::AddCustom => Some(UiAction::Scroll(288.0)),
        },
        KeyInput::Home => match snapshot.mode {
            DrawerMode::Grid => Some(UiAction::ScrollGridRows(-10_000)),
            DrawerMode::Customize | DrawerMode::AddCustom => Some(UiAction::Scroll(-100_000.0)),
        },
        KeyInput::End => match snapshot.mode {
            DrawerMode::Grid => Some(UiAction::ScrollGridRows(10_000)),
            DrawerMode::Customize | DrawerMode::AddCustom => Some(UiAction::Scroll(100_000.0)),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AppKey;
    use crate::ui::contract::{IconSource, MenuTree, Theme, UiItem};
    use crate::ui::layout::layout_drawer;

    #[test]
    fn escape_precedence_matches_handoff() {
        let mut snap = UiSnapshot::empty_for_mode(DrawerMode::AddCustom, Theme::default());
        assert_eq!(
            resolve_key(&snap, &KeyInput::Escape),
            Some(UiAction::SetMode(DrawerMode::Customize))
        );

        snap.mode = DrawerMode::Customize;
        snap.filter = "ktts".into();
        assert_eq!(
            resolve_key(&snap, &KeyInput::Escape),
            Some(UiAction::SetFilter(String::new()))
        );

        snap.filter.clear();
        assert_eq!(
            resolve_key(&snap, &KeyInput::Escape),
            Some(UiAction::SetMode(DrawerMode::Grid))
        );

        snap.mode = DrawerMode::Grid;
        assert_eq!(
            resolve_key(&snap, &KeyInput::Escape),
            Some(UiAction::CloseDrawer)
        );

        snap.active_menu = Some(MenuTree {
            items: vec![],
            open_submenu_path: vec![7],
        });
        assert_eq!(
            resolve_key(&snap, &KeyInput::Escape),
            Some(UiAction::CloseSubmenu)
        );
    }

    #[test]
    fn xembed_cell_never_emits_sni_activation() {
        let mut snap = UiSnapshot::empty_for_mode(DrawerMode::Grid, Theme::default());
        let key = AppKey::try_new("copyq").unwrap();
        snap.drawer_items.push(UiItem {
            key: key.clone(),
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
        let layout = layout_drawer(&snap, &LayoutMetrics::default(), (1920, 1080));
        let cell = &layout.grid_cells[0].cell_rect;
        let target = HitTarget::AppCell(key);
        let action = resolve_click(
            &snap,
            &layout.hit_regions,
            Some(&target),
            PointerClick {
                x: cell.x + 5,
                y: cell.y + 5,
                global_x: 100,
                global_y: 100,
                button: MouseButton::Left,
            },
        );
        assert_eq!(action, None);
    }
}
