//! Core tray domain model: identity, visibility states, and deterministic item ordering.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};

/// Validated lowercase identifier for a tray application across restarts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct AppKey(String);

impl<'de> Deserialize<'de> for AppKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::try_new(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid app key: {raw:?}")))
    }
}

impl AppKey {
    /// Normalize an arbitrary app identifier (`WM_CLASS`, SNI `Id`, or binary name).
    #[must_use]
    pub fn try_new(raw: &str) -> Option<Self> {
        let normalized: String = raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        if normalized.is_empty() {
            None
        } else {
            Some(Self(normalized))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AppKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a managed tray application is placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    #[default]
    Visible,
    Collapsed,
    Hidden,
}

/// Live execution state of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Active,
    NeedsAttention,
    Starting,
    Stopped,
}

/// Backing protocol for a tray entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemProtocol {
    XEmbed,
    Sni,
    LauncherOnly,
}

/// Logical tray item tracked by the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayItem {
    pub key: AppKey,
    pub name: String,
    pub tooltip: Option<String>,
    pub visibility: Visibility,
    pub run_state: RunState,
    pub protocol: ItemProtocol,
    pub pid: Option<u32>,
    pub command: Vec<String>,
    pub icon_name: Option<String>,
    pub pinned: bool,
    pub shadowed_by_sni: bool,
}

/// Payload passed when a live `XEmbed` or SNI client docks or updates.
#[derive(Debug, Clone)]
pub struct LiveItemInput {
    pub key: AppKey,
    pub name: String,
    pub protocol: ItemProtocol,
    pub pid: Option<u32>,
    pub tooltip: Option<String>,
    pub command: Vec<String>,
    pub attention: bool,
}

/// Authoritative in-memory state of all managed tray items.
#[derive(Debug, Default)]
pub struct TrayState {
    default_visibility: Visibility,
    saved_rules: BTreeMap<AppKey, Visibility>,
    items: BTreeMap<AppKey, TrayItem>,
}

impl TrayState {
    #[must_use]
    pub fn new(default_visibility: Visibility) -> Self {
        Self {
            default_visibility,
            saved_rules: BTreeMap::new(),
            items: BTreeMap::new(),
        }
    }

    pub fn set_default_visibility(&mut self, default_visibility: Visibility) {
        self.default_visibility = default_visibility;
    }

    pub fn apply_saved_rule(&mut self, key: &AppKey, visibility: Visibility) {
        self.set_visibility(key, visibility);
    }

    /// Insert or refresh a live `XEmbed`/SNI client; preserves existing visibility, pinned state,
    /// icon, and command (when the input command is empty). Returns an existing `XEmbed` key
    /// shadowed by PID dedup.
    pub fn upsert_live(&mut self, input: LiveItemInput) -> Option<AppKey> {
        let mut shadowed_xembed = None;
        if input.protocol == ItemProtocol::Sni
            && let Some(pid) = input.pid
        {
            for item in self.items.values_mut() {
                if item.protocol == ItemProtocol::XEmbed
                    && item.pid == Some(pid)
                    && item.key != input.key
                {
                    item.shadowed_by_sni = true;
                    shadowed_xembed = Some(item.key.clone());
                }
            }
        }

        let is_shadowed = input.protocol == ItemProtocol::XEmbed
            && input.pid.is_some_and(|pid| {
                self.items.values().any(|it| {
                    it.protocol == ItemProtocol::Sni && it.pid == Some(pid) && it.key != input.key
                })
            });

        let existing = self.items.get(&input.key);
        let visibility = existing
            .map(|it| it.visibility)
            .or_else(|| self.saved_rules.get(&input.key).copied())
            .unwrap_or(self.default_visibility);
        let pinned = existing.is_some_and(|it| it.pinned);
        let icon_name = existing.and_then(|it| it.icon_name.clone());
        let command = if input.command.is_empty() {
            existing.map(|it| it.command.clone()).unwrap_or_default()
        } else {
            input.command
        };
        let run_state = if input.attention {
            RunState::NeedsAttention
        } else {
            RunState::Active
        };
        // A pinned entry keeps the user-facing name it was given in Customize.
        let name = match existing {
            Some(prev) if prev.pinned && !prev.name.trim().is_empty() => prev.name.clone(),
            _ => input.name.clone(),
        };

        self.items.insert(
            input.key.clone(),
            TrayItem {
                key: input.key,
                name,
                tooltip: input.tooltip,
                visibility,
                run_state,
                protocol: input.protocol,
                pid: input.pid,
                command,
                icon_name,
                pinned,
                shadowed_by_sni: is_shadowed,
            },
        );

        shadowed_xembed
    }

    /// Pin an inactive / stopped utility directly into the collapsed drawer.
    pub fn pin_stopped(
        &mut self,
        key: AppKey,
        name: String,
        command: Vec<String>,
        icon_name: Option<String>,
    ) {
        self.saved_rules.insert(key.clone(), Visibility::Collapsed);
        if let Some(existing) = self.items.get_mut(&key) {
            existing.visibility = Visibility::Collapsed;
            existing.pinned = true;
            if existing.command.is_empty() {
                existing.command = command;
            }
            if existing.icon_name.is_none() {
                existing.icon_name = icon_name;
            }
            return;
        }
        self.items.insert(
            key.clone(),
            TrayItem {
                key,
                name,
                tooltip: None,
                visibility: Visibility::Collapsed,
                run_state: RunState::Stopped,
                protocol: ItemProtocol::LauncherOnly,
                pid: None,
                command,
                icon_name,
                pinned: true,
                shadowed_by_sni: false,
            },
        );
    }

    /// Handle client disconnect: transition pinned items to `Stopped`, remove ephemeral ones.
    pub fn mark_disconnected(&mut self, key: &AppKey) {
        let Some(item) = self.items.get_mut(key) else {
            return;
        };
        let pid = item.pid;
        let was_sni = item.protocol == ItemProtocol::Sni;
        if item.pinned {
            item.run_state = RunState::Stopped;
            item.protocol = ItemProtocol::LauncherOnly;
            item.pid = None;
            item.shadowed_by_sni = false;
        } else {
            self.items.remove(key);
        }
        // SNI disconnect lifts the shadow on its XEmbed fallback for the same process.
        if was_sni && let Some(pid) = pid {
            for it in self.items.values_mut() {
                if it.protocol == ItemProtocol::XEmbed && it.pid == Some(pid) {
                    it.shadowed_by_sni = false;
                }
            }
        }
    }

    pub fn mark_starting(&mut self, key: &AppKey) {
        if let Some(item) = self.items.get_mut(key)
            && item.run_state == RunState::Stopped
        {
            item.run_state = RunState::Starting;
        }
    }

    pub fn finish_starting_timeout(&mut self, key: &AppKey) {
        if let Some(item) = self.items.get_mut(key)
            && item.run_state == RunState::Starting
        {
            item.run_state = RunState::Stopped;
        }
    }

    pub fn set_visibility(&mut self, key: &AppKey, visibility: Visibility) {
        self.saved_rules.insert(key.clone(), visibility);
        if let Some(item) = self.items.get_mut(key) {
            item.visibility = visibility;
        }
    }

    /// One-click `×` in Customize drawer: running -> back to visible strip; stopped -> removed.
    pub fn one_click_remove_from_drawer(&mut self, key: &AppKey) {
        let Some(item) = self.items.get(key) else {
            return;
        };
        if matches!(item.run_state, RunState::Active | RunState::NeedsAttention) {
            self.set_visibility(key, Visibility::Visible);
        } else {
            self.items.remove(key);
            self.saved_rules.remove(key);
        }
    }

    #[must_use]
    pub fn get(&self, key: &AppKey) -> Option<&TrayItem> {
        self.items.get(key)
    }

    #[must_use]
    pub fn is_shadowed_xembed(&self, key: &AppKey) -> bool {
        self.items.get(key).is_some_and(|it| it.shadowed_by_sni)
    }

    #[must_use]
    pub fn visible_items(&self) -> Vec<&TrayItem> {
        self.items
            .values()
            .filter(|it| !it.shadowed_by_sni && it.visibility == Visibility::Visible)
            .collect()
    }

    #[must_use]
    pub fn collapsed_items(&self) -> Vec<&TrayItem> {
        self.items
            .values()
            .filter(|it| !it.shadowed_by_sni && it.visibility == Visibility::Collapsed)
            .collect()
    }

    #[must_use]
    pub fn hidden_items(&self) -> Vec<&TrayItem> {
        self.items
            .values()
            .filter(|it| !it.shadowed_by_sni && it.visibility == Visibility::Hidden)
            .collect()
    }

    #[must_use]
    pub fn all_items(&self) -> Vec<&TrayItem> {
        self.items
            .values()
            .filter(|it| !it.shadowed_by_sni)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_key_normalizes_and_rejects_empty() {
        assert_eq!(AppKey::try_new("  CopyQ ").unwrap().as_str(), "copyq");
        assert_eq!(
            AppKey::try_new("Desk_Buddy!").unwrap().as_str(),
            "desk_buddy"
        );
        assert!(AppKey::try_new("   ").is_none());
    }

    #[test]
    fn one_click_remove_uncollapses_running_and_deletes_stopped() {
        let mut state = TrayState::new(Visibility::Visible);
        let copyq = AppKey::try_new("copyq").unwrap();
        let ktts = AppKey::try_new("ktts").unwrap();

        state.upsert_live(LiveItemInput {
            key: copyq.clone(),
            name: "CopyQ".into(),
            protocol: ItemProtocol::XEmbed,
            pid: Some(100),
            tooltip: None,
            command: vec!["copyq".into()],
            attention: false,
        });
        state.set_visibility(&copyq, Visibility::Collapsed);
        state.pin_stopped(ktts.clone(), "Kokoro TTS".into(), vec!["ktts".into()], None);

        state.one_click_remove_from_drawer(&copyq);
        assert_eq!(state.get(&copyq).unwrap().visibility, Visibility::Visible);

        state.one_click_remove_from_drawer(&ktts);
        assert!(state.get(&ktts).is_none());
    }

    #[test]
    fn pid_dedup_prefers_sni_over_xembed_for_same_pid() {
        let mut state = TrayState::new(Visibility::Visible);
        let xembed_key = AppKey::try_new("blueman-applet").unwrap();
        let sni_key = AppKey::try_new("blueman").unwrap();

        state.upsert_live(LiveItemInput {
            key: xembed_key.clone(),
            name: "Blueman".into(),
            protocol: ItemProtocol::XEmbed,
            pid: Some(794),
            tooltip: None,
            command: vec!["blueman-applet".into()],
            attention: false,
        });
        let shadowed = state.upsert_live(LiveItemInput {
            key: sni_key.clone(),
            name: "Blueman".into(),
            protocol: ItemProtocol::Sni,
            pid: Some(794),
            tooltip: None,
            command: vec!["blueman-applet".into()],
            attention: false,
        });

        assert_eq!(shadowed.as_ref(), Some(&xembed_key));
        assert!(state.is_shadowed_xembed(&xembed_key));
        assert_eq!(state.visible_items().len(), 1);
        assert_eq!(state.visible_items()[0].key, sni_key);
    }

    #[test]
    fn mark_disconnected_on_sni_unshadows_xembed_same_pid() {
        let mut state = TrayState::new(Visibility::Visible);
        let xembed_key = AppKey::try_new("blueman-applet").unwrap();
        let sni_key = AppKey::try_new("blueman").unwrap();

        state.upsert_live(LiveItemInput {
            key: xembed_key.clone(),
            name: "Blueman".into(),
            protocol: ItemProtocol::XEmbed,
            pid: Some(794),
            tooltip: None,
            command: vec!["blueman-applet".into()],
            attention: false,
        });
        state.upsert_live(LiveItemInput {
            key: sni_key.clone(),
            name: "Blueman".into(),
            protocol: ItemProtocol::Sni,
            pid: Some(794),
            tooltip: None,
            command: vec!["blueman-applet".into()],
            attention: false,
        });

        assert!(state.is_shadowed_xembed(&xembed_key));
        state.mark_disconnected(&sni_key);

        assert!(!state.is_shadowed_xembed(&xembed_key));
        assert_eq!(state.visible_items().len(), 1);
        assert_eq!(state.visible_items()[0].key, xembed_key);
    }

    #[test]
    fn upsert_live_reconnect_preserves_pinned_command() {
        let mut state = TrayState::new(Visibility::Visible);
        let ktts = AppKey::try_new("ktts").unwrap();

        state.pin_stopped(
            ktts.clone(),
            "Kokoro TTS".into(),
            vec!["ktts".into(), "--tray".into()],
            None,
        );
        state.upsert_live(LiveItemInput {
            key: ktts.clone(),
            name: "Kokoro TTS".into(),
            protocol: ItemProtocol::Sni,
            pid: Some(4242),
            tooltip: None,
            command: vec![],
            attention: false,
        });

        let item = state.get(&ktts).unwrap();
        assert_eq!(item.command, vec!["ktts", "--tray"]);
        assert!(item.pinned);
    }

    #[test]
    fn mark_disconnected_transitions_pinned_to_stopped() {
        let mut state = TrayState::new(Visibility::Visible);
        let ktts = AppKey::try_new("ktts").unwrap();

        state.pin_stopped(ktts.clone(), "Kokoro TTS".into(), vec!["ktts".into()], None);
        state.upsert_live(LiveItemInput {
            key: ktts.clone(),
            name: "Kokoro TTS".into(),
            protocol: ItemProtocol::Sni,
            pid: Some(4242),
            tooltip: None,
            command: vec!["ktts".into()],
            attention: false,
        });

        state.mark_disconnected(&ktts);

        let item = state.get(&ktts).unwrap();
        assert_eq!(item.run_state, RunState::Stopped);
        assert_eq!(item.protocol, ItemProtocol::LauncherOnly);
        assert_eq!(item.pid, None);
    }
}
