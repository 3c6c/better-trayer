//! D-Bus `StatusNotifierWatcher` / `StatusNotifierHost` and `StatusNotifierItem` client (`zbus`).

use std::collections::{HashMap, HashSet};
use std::future::poll_fn;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use zbus::export::futures_core::Stream;
use zbus::fdo::DBusProxy;
use zbus::names::WellKnownName;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, OwnedObjectPath, interface};

async fn next_stream_item<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

use crate::icons::{IconCache, RasterIcon, select_best_sni_pixmap};
use crate::model::AppKey;
use crate::protocol::xembed::read_proc_exe_and_cmdline;
use crate::ui::contract::{MouseButton, ScrollAxis};

const WATCHER_BUS: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

/// Snapshot of a live D-Bus `StatusNotifierItem`.
#[derive(Debug, Clone)]
pub struct SniItemData {
    pub service_key: String,
    pub bus_name: String,
    pub object_path: String,
    pub key: AppKey,
    pub name: String,
    pub tooltip: Option<String>,
    pub attention: bool,
    pub pid: Option<u32>,
    pub command: Vec<String>,
    pub icon_name: Option<String>,
    pub icon_theme_path: Option<PathBuf>,
    pub icon_pixmaps: Vec<(i32, i32, Vec<u8>)>,
    pub menu_path: Option<String>,
}

impl SniItemData {
    /// Resolve the best icon for this item at `target_size`.
    #[must_use]
    pub fn resolve_icon(&self, cache: &mut IconCache, target_size: u32) -> Option<RasterIcon> {
        if let Some(name) = self.icon_name.as_deref().filter(|s| !s.trim().is_empty())
            && let Some(icon) = cache.resolve(name, self.icon_theme_path.as_deref(), target_size)
        {
            return Some(icon);
        }
        select_best_sni_pixmap(&self.icon_pixmaps, target_size)
    }
}

/// Events emitted by [`SniService`] into the daemon loop.
#[derive(Debug, Clone)]
pub enum SniEvent {
    ItemUpserted(Box<SniItemData>),
    ItemRemoved { service_key: String, key: AppKey },
}

#[derive(Default)]
struct WatcherState {
    items: HashSet<String>,
    hosts: HashSet<String>,
}

struct WatcherInterface {
    state: Arc<Mutex<WatcherState>>,
    notify_tx: mpsc::UnboundedSender<WatcherMsg>,
}

enum WatcherMsg {
    Registered(String),
    Unregistered(String),
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl WatcherInterface {
    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(ToString::to_string).unwrap_or_default();
        let full = normalize_sni_service(service, &sender);
        let inserted = {
            let mut st = self.state.lock().expect("watcher state lock poisoned");
            st.items.insert(full.clone())
        };
        if inserted {
            let _ = Self::status_notifier_item_registered(&emitter, &full).await;
            let _ = self.notify_tx.send(WatcherMsg::Registered(full));
        }
        Ok(())
    }

    async fn register_status_notifier_host(
        &self,
        service: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let inserted = {
            let mut st = self.state.lock().expect("watcher state lock poisoned");
            st.hosts.insert(service.to_owned())
        };
        if inserted {
            let _ = Self::status_notifier_host_registered(&emitter).await;
        }
        Ok(())
    }

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        let st = self.state.lock().expect("watcher state lock poisoned");
        st.items.iter().cloned().collect()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        let st = self.state.lock().expect("watcher state lock poisoned");
        !st.hosts.is_empty()
    }

    #[zbus(property)]
    #[expect(
        clippy::unused_self,
        reason = "required by zbus #[interface] property signature"
    )]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_service = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait ExternalWatcher {
    fn register_status_notifier_host(&self, service: &str) -> zbus::Result<()>;

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> zbus::Result<Vec<String>>;

    #[zbus(signal)]
    fn status_notifier_item_registered(&self, service: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    fn status_notifier_item_unregistered(&self, service: &str) -> zbus::Result<()>;
}

#[zbus::proxy(interface = "org.kde.StatusNotifierItem", assume_defaults = false)]
trait StatusNotifierItemProxy {
    fn activate(&self, x: i32, y: i32) -> zbus::Result<()>;
    fn secondary_activate(&self, x: i32, y: i32) -> zbus::Result<()>;
    fn context_menu(&self, x: i32, y: i32) -> zbus::Result<()>;
    fn scroll(&self, delta: i32, orientation: &str) -> zbus::Result<()>;

    #[zbus(property)]
    fn id(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn title(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn status(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn icon_name(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn icon_theme_path(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn icon_pixmap(&self) -> zbus::Result<Vec<(i32, i32, Vec<u8>)>>;
    #[zbus(property)]
    fn tool_tip(&self) -> zbus::Result<(String, Vec<(i32, i32, Vec<u8>)>, String, String)>;
    #[zbus(property)]
    fn menu(&self) -> zbus::Result<OwnedObjectPath>;
}

/// Active SNI subsystem handle owned by the daemon.
pub struct SniService {
    conn: Connection,
    items: Arc<Mutex<HashMap<String, SniItemData>>>,
}

impl SniService {
    /// Start the SNI watcher (or attach as a `StatusNotifierHost` if another watcher owns the name).
    ///
    /// # Errors
    /// Returns an error if the session D-Bus connection cannot be established.
    pub async fn start(event_tx: mpsc::UnboundedSender<SniEvent>) -> Result<Self> {
        let conn = Connection::session()
            .await
            .context("connecting to session D-Bus for SNI")?;
        Self::start_on_connection(conn, event_tx).await
    }

    /// Start SNI on an explicit D-Bus [`Connection`] (used by tests and `start`).
    ///
    /// # Errors
    /// Returns an error if registering the host or watcher fails.
    ///
    /// # Panics
    /// Panics if internal watcher mutexes are poisoned.
    #[expect(
        clippy::too_many_lines,
        reason = "initializes watcher/host tasks and registration loop together"
    )]
    pub async fn start_on_connection(
        conn: Connection,
        event_tx: mpsc::UnboundedSender<SniEvent>,
    ) -> Result<Self> {
        let items = Arc::new(Mutex::new(HashMap::<String, SniItemData>::new()));
        let host_name = format!("org.kde.StatusNotifierHost-{}", std::process::id());
        let _ = conn
            .request_name(WellKnownName::try_from(host_name.as_str())?)
            .await;

        let watcher_state = Arc::new(Mutex::new(WatcherState::default()));
        {
            let mut st = watcher_state.lock().expect("watcher state lock poisoned");
            st.hosts.insert(host_name.clone());
        }
        let (notify_tx, mut notify_rx) = mpsc::unbounded_channel();

        let served_watcher = {
            let iface = WatcherInterface {
                state: Arc::clone(&watcher_state),
                notify_tx: notify_tx.clone(),
            };
            conn.object_server().at(WATCHER_PATH, iface).await.is_ok()
                && conn
                    .request_name(WellKnownName::try_from(WATCHER_BUS)?)
                    .await
                    .is_ok()
        };

        if served_watcher {
            // Monitor NameOwnerChanged so exited SNI apps clean up immediately.
            let conn_watch = conn.clone();
            let state_watch = Arc::clone(&watcher_state);
            let tx_watch = notify_tx.clone();
            tokio::spawn(async move {
                if let Ok(dbus) = DBusProxy::new(&conn_watch).await
                    && let Ok(mut stream) = dbus.receive_name_owner_changed().await
                {
                    while let Some(sig) = next_stream_item(&mut stream).await {
                        if let Ok(args) = sig.args()
                            && args.new_owner().is_none()
                        {
                            let gone = args.name().as_str();
                            let removed: Vec<String> = {
                                let mut st =
                                    state_watch.lock().expect("watcher state lock poisoned");
                                let matches: Vec<String> = st
                                    .items
                                    .iter()
                                    .filter(|svc| split_service(svc).0 == gone)
                                    .cloned()
                                    .collect();
                                for m in &matches {
                                    st.items.remove(m);
                                }
                                matches
                            };
                            for svc in removed {
                                let _ = tx_watch.send(WatcherMsg::Unregistered(svc));
                            }
                        }
                    }
                }
            });
        } else {
            // Coexist peacefully with an existing watcher (e.g. KDE Plasma / another host).
            let conn_ext = conn.clone();
            let tx_ext = notify_tx.clone();
            tokio::spawn(async move {
                if let Ok(proxy) = ExternalWatcherProxy::new(&conn_ext).await {
                    let _ = proxy.register_status_notifier_host(&host_name).await;
                    if let Ok(existing) = proxy.registered_status_notifier_items().await {
                        for svc in existing {
                            let _ = tx_ext.send(WatcherMsg::Registered(svc));
                        }
                    }
                    let reg = proxy.receive_status_notifier_item_registered().await.ok();
                    let unreg = proxy.receive_status_notifier_item_unregistered().await.ok();
                    if let Some(mut s) = reg {
                        let tx2 = tx_ext.clone();
                        tokio::spawn(async move {
                            while let Some(sig) = next_stream_item(&mut s).await {
                                if let Ok(args) = sig.args() {
                                    let _ =
                                        tx2.send(WatcherMsg::Registered(args.service.to_owned()));
                                }
                            }
                        });
                    }
                    if let Some(mut s) = unreg {
                        tokio::spawn(async move {
                            while let Some(sig) = next_stream_item(&mut s).await {
                                if let Ok(args) = sig.args() {
                                    let _ = tx_ext
                                        .send(WatcherMsg::Unregistered(args.service.to_owned()));
                                }
                            }
                        });
                    }
                }
            });
        }

        // Process registration/unregistration events asynchronously.
        let conn_loop = conn.clone();
        let items_loop = Arc::clone(&items);
        tokio::spawn(async move {
            while let Some(msg) = notify_rx.recv().await {
                match msg {
                    WatcherMsg::Registered(service_key) => {
                        match fetch_sni_item(&conn_loop, &service_key).await {
                            Ok(data) => {
                                items_loop
                                    .lock()
                                    .expect("sni items lock poisoned")
                                    .insert(service_key.clone(), data.clone());
                                let _ = event_tx.send(SniEvent::ItemUpserted(Box::new(data)));
                            }
                            Err(err) => {
                                tracing::warn!(%service_key, error = %err, "failed to inspect SNI item");
                            }
                        }
                    }
                    WatcherMsg::Unregistered(service_key) => {
                        let removed = items_loop
                            .lock()
                            .expect("sni items lock poisoned")
                            .remove(&service_key);
                        if let Some(data) = removed {
                            let _ = event_tx.send(SniEvent::ItemRemoved {
                                service_key,
                                key: data.key,
                            });
                        }
                    }
                }
            }
        });

        Ok(Self { conn, items })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Look up a live SNI item by [`AppKey`].
    ///
    /// # Panics
    /// Panics if the internal item map mutex is poisoned.
    #[must_use]
    pub fn item_by_key(&self, key: &AppKey) -> Option<SniItemData> {
        let map = self.items.lock().expect("sni items lock poisoned");
        map.values().find(|it| &it.key == key).cloned()
    }

    /// Invoke `Activate`, `SecondaryActivate`, or `ContextMenu` on an SNI item.
    ///
    /// # Errors
    /// Returns an error if the D-Bus proxy or call fails.
    pub async fn activate(&self, key: &AppKey, button: MouseButton, x: i32, y: i32) -> Result<()> {
        let Some(item) = self.item_by_key(key) else {
            return Ok(());
        };
        let proxy = StatusNotifierItemProxyProxy::builder(&self.conn)
            .destination(item.bus_name)
            .path(item.object_path)
            .build()
            .await?;
        match button {
            MouseButton::Left => proxy.activate(x, y).await?,
            MouseButton::Middle => proxy.secondary_activate(x, y).await?,
            MouseButton::Right => proxy.context_menu(x, y).await?,
        }
        Ok(())
    }

    /// Invoke `Scroll` on an SNI item.
    ///
    /// # Errors
    /// Returns an error if the D-Bus call fails.
    pub async fn scroll(&self, key: &AppKey, delta: i32, axis: ScrollAxis) -> Result<()> {
        let Some(item) = self.item_by_key(key) else {
            return Ok(());
        };
        let proxy = StatusNotifierItemProxyProxy::builder(&self.conn)
            .destination(item.bus_name)
            .path(item.object_path)
            .build()
            .await?;
        let orientation = match axis {
            ScrollAxis::Vertical => "vertical",
            ScrollAxis::Horizontal => "horizontal",
        };
        proxy.scroll(delta, orientation).await?;
        Ok(())
    }
}

fn normalize_sni_service(service: &str, sender: &str) -> String {
    if service.starts_with('/') {
        format!("{sender}{service}")
    } else if service.contains('/') {
        service.to_owned()
    } else {
        format!("{service}/StatusNotifierItem")
    }
}

fn split_service(service_key: &str) -> (&str, &str) {
    if let Some((bus, _)) = service_key.split_once('/') {
        (bus, &service_key[bus.len()..])
    } else {
        (service_key, "/StatusNotifierItem")
    }
}

async fn fetch_sni_item(conn: &Connection, service_key: &str) -> Result<SniItemData> {
    let (bus_name, object_path) = split_service(service_key);
    let proxy = StatusNotifierItemProxyProxy::builder(conn)
        .destination(bus_name.to_owned())
        .path(object_path.to_owned())
        .build()
        .await
        .context("building StatusNotifierItem proxy")?;

    let raw_id = proxy.id().await.unwrap_or_default();
    let title = proxy.title().await.unwrap_or_default();
    let status = proxy.status().await.unwrap_or_default();
    let icon_name = proxy
        .icon_name()
        .await
        .ok()
        .filter(|s| !s.trim().is_empty());
    let icon_theme_path = proxy
        .icon_theme_path()
        .await
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let icon_pixmaps = proxy.icon_pixmap().await.unwrap_or_default();
    let tooltip = proxy.tool_tip().await.ok().and_then(|(_, _, t, body)| {
        let combined = if body.trim().is_empty() {
            t
        } else if t.trim().is_empty() {
            body
        } else {
            format!("{t} — {body}")
        };
        if combined.trim().is_empty() {
            None
        } else {
            Some(combined)
        }
    });
    let menu_path = proxy
        .menu()
        .await
        .ok()
        .map(|p| p.as_str().to_owned())
        .filter(|p| !p.is_empty() && p != "/NO_DBUSMENU");

    let pid = resolve_dbus_pid(conn, bus_name).await;
    let (exe_name, command) = pid.map_or((None, Vec::new()), read_proc_exe_and_cmdline);

    // Identity order: the executable basename when it is a prefix of the SNI Id (stable and
    // matches config rules, e.g. Discord's Id "discord_status_icon_1" -> "discord"), then the
    // Id itself (needed for interpreted apps like blueman whose exe is "python3"), then the
    // executable, then the bus name.
    let id_key = AppKey::try_new(&raw_id);
    let exe_key = exe_name.as_deref().and_then(AppKey::try_new);
    let key = exe_key
        .clone()
        .filter(|exe| {
            id_key
                .as_ref()
                .is_some_and(|id| id.as_str().starts_with(exe.as_str()))
        })
        .or(id_key)
        .or(exe_key)
        .or_else(|| AppKey::try_new(bus_name))
        .unwrap_or_else(|| AppKey::try_new("sni-item").expect("static key valid"));

    let name = if !title.trim().is_empty() {
        title
    } else if !raw_id.trim().is_empty() {
        raw_id
    } else {
        exe_name.unwrap_or_else(|| key.as_str().to_owned())
    };

    Ok(SniItemData {
        service_key: service_key.to_owned(),
        bus_name: bus_name.to_owned(),
        object_path: object_path.to_owned(),
        key,
        name,
        tooltip,
        attention: status.eq_ignore_ascii_case("NeedsAttention"),
        pid,
        command,
        icon_name,
        icon_theme_path,
        icon_pixmaps,
        menu_path,
    })
}

async fn resolve_dbus_pid(conn: &Connection, bus_name: &str) -> Option<u32> {
    let dbus = DBusProxy::new(conn).await.ok()?;
    let name: zbus::names::BusName<'_> = bus_name.try_into().ok()?;
    dbus.get_connection_unix_process_id(name).await.ok()
}
