//! Client for `com.canonical.dbusmenu` (SNI right-click context menu fetching & activation).

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use zbus::{Connection, OwnedVariant, Variant};

use crate::icons::IconCache;
use crate::ui::contract::{IconSource, MenuNode, MenuToggle, MenuTree};

type RawMenuLayout = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);

#[zbus::proxy(interface = "com.canonical.dbusmenu", assume_defaults = false)]
trait DbusMenu {
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: &[&str],
    ) -> zbus::Result<(u32, RawMenuLayout)>;

    fn about_to_show(&self, id: i32) -> zbus::Result<bool>;

    fn event(
        &self,
        id: i32,
        event_id: &str,
        data: &Variant<'_>,
        timestamp: u32,
    ) -> zbus::Result<()>;
}

/// Fetch a full `com.canonical.dbusmenu` layout tree and convert it to [`MenuTree`].
///
/// # Errors
/// Returns an error if the D-Bus proxy cannot be built or `GetLayout` fails.
pub async fn fetch_menu(
    conn: &Connection,
    service: &str,
    path: &str,
    icon_cache: &mut IconCache,
) -> Result<MenuTree> {
    let proxy = DbusMenuProxy::builder(conn)
        .destination(service.to_owned())
        .path(path.to_owned())
        .build()
        .await
        .context("building com.canonical.dbusmenu proxy")?;

    let _ = proxy.about_to_show(0).await;
    let (_revision, root) = proxy
        .get_layout(0, -1, &[])
        .await
        .context("calling com.canonical.dbusmenu.GetLayout")?;

    let items = root
        .2
        .iter()
        .filter_map(|child| parse_menu_value(child, icon_cache))
        .collect();

    Ok(MenuTree {
        items,
        open_submenu_path: Vec::new(),
    })
}

/// Trigger `com.canonical.dbusmenu.Event(id, "clicked", ...)` on an SNI menu item.
///
/// # Errors
/// Returns an error if the D-Bus call fails.
pub async fn activate_menu_item(
    conn: &Connection,
    service: &str,
    path: &str,
    item_id: i32,
) -> Result<()> {
    let proxy = DbusMenuProxy::builder(conn)
        .destination(service.to_owned())
        .path(path.to_owned())
        .build()
        .await
        .context("building com.canonical.dbusmenu proxy")?;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as u32);
    proxy
        .event(item_id, "clicked", &Variant::I32(0), ts)
        .await
        .context("calling com.canonical.dbusmenu.Event")?;
    Ok(())
}

fn parse_menu_value(val: &OwnedVariant, icon_cache: &mut IconCache) -> Option<MenuNode> {
    let raw: RawMenuLayout = val.try_clone().ok()?.try_into().ok()?;
    parse_raw_node(&raw, icon_cache)
}

fn parse_raw_node(raw: &RawMenuLayout, icon_cache: &mut IconCache) -> Option<MenuNode> {
    let (id, props, children_raw) = raw;

    let visible = prop_bool(props, "visible").unwrap_or(true);
    if !visible {
        return None;
    }

    let is_sep = prop_str(props, "type").is_some_and(|t| t == "separator");
    let enabled = prop_bool(props, "enabled").unwrap_or(true);
    let label = prop_str(props, "label")
        .map(|s| strip_dbusmenu_mnemonics(&s))
        .unwrap_or_default();

    let toggle_state = prop_i32(props, "toggle-state").unwrap_or(0);
    let toggle = match prop_str(props, "toggle-type").as_deref() {
        Some("checkmark") => MenuToggle::Checkmark(toggle_state == 1),
        Some("radio") => MenuToggle::Radio(toggle_state == 1),
        _ => MenuToggle::None,
    };

    let icon = prop_str(props, "icon-name")
        .filter(|s| !s.trim().is_empty())
        .and_then(|name| icon_cache.resolve(&name, None, 16))
        .map(|r| IconSource::Rgba {
            width: r.width,
            height: r.height,
            pixels: r.pixels,
        });

    let children = children_raw
        .iter()
        .filter_map(|child| parse_menu_value(child, icon_cache))
        .collect();

    Some(MenuNode {
        id: *id,
        label,
        enabled,
        separator: is_sep,
        toggle,
        icon,
        children,
    })
}

fn strip_dbusmenu_mnemonics(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '_' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn prop_str(props: &HashMap<String, OwnedVariant>, key: &str) -> Option<String> {
    let val = props.get(key)?;
    <&str>::try_from(val).ok().map(str::to_owned)
}

fn prop_bool(props: &HashMap<String, OwnedVariant>, key: &str) -> Option<bool> {
    bool::try_from(props.get(key)?).ok()
}

fn prop_i32(props: &HashMap<String, OwnedVariant>, key: &str) -> Option<i32> {
    i32::try_from(props.get(key)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_dbusmenu_underscore_mnemonics() {
        assert_eq!(strip_dbusmenu_mnemonics("_Preferences"), "Preferences");
        assert_eq!(strip_dbusmenu_mnemonics("Save __As"), "Save _As");
    }
}
