use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use better_trayer::icons::IconCache;
use better_trayer::protocol::dbusmenu::{activate_menu_item, fetch_menu};
use better_trayer::protocol::sni::{SniEvent, SniService};
use tokio::sync::mpsc;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Str, Variant, interface};

type ToolTipTuple = (String, Vec<(i32, i32, Vec<u8>)>, String, String);
type RawMenuNode = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);

struct MockItem;

#[expect(
    clippy::unused_self,
    reason = "required by zbus #[interface] macro signatures"
)]
#[interface(name = "org.kde.StatusNotifierItem")]
impl MockItem {
    #[zbus(property)]
    fn id(&self) -> String {
        "mock-tts".to_owned()
    }
    #[zbus(property)]
    fn title(&self) -> String {
        "Mock Kokoro TTS".to_owned()
    }
    #[zbus(property)]
    fn status(&self) -> String {
        "Active".to_owned()
    }
    #[zbus(property)]
    fn icon_name(&self) -> String {
        String::new()
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> String {
        String::new()
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        vec![(1, 1, vec![0xff, 0x3e, 0xa7, 0xd0])]
    }
    #[zbus(property)]
    fn tool_tip(&self) -> ToolTipTuple {
        (String::new(), vec![], "Mock TTS".into(), "Ready".into())
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from("/Menu").unwrap()
    }
}

struct MockMenu {
    clicked: Arc<AtomicI32>,
}

#[expect(
    clippy::unused_self,
    reason = "required by zbus #[interface] macro signatures"
)]
#[interface(name = "com.canonical.dbusmenu")]
impl MockMenu {
    fn about_to_show(&self, id: i32) -> bool {
        let _ = id;
        false
    }

    fn get_layout(&self, parent_id: i32, depth: i32, props: Vec<String>) -> (u32, RawMenuNode) {
        let _ = (parent_id, depth, props);
        let mut child_props = HashMap::new();
        child_props.insert("label".to_owned(), OwnedVariant::from(Str::from("_Speak")));
        child_props.insert("enabled".to_owned(), OwnedVariant::from(true));
        child_props.insert("visible".to_owned(), OwnedVariant::from(true));
        let child = (42i32, child_props, Vec::<OwnedVariant>::new());
        let child_val = OwnedVariant::try_from(Variant::from(child)).unwrap();
        (1u32, (0i32, HashMap::new(), vec![child_val]))
    }

    fn event(&self, id: i32, event_id: &str, data: Variant<'_>, ts: u32) {
        let _ = (data, ts);
        if event_id == "clicked" {
            self.clicked.store(id, Ordering::SeqCst);
        }
    }
}

#[tokio::test]
async fn sni_watcher_discovers_item_and_fetches_dbusmenu() {
    // Only run when DBUS_SESSION_BUS_ADDRESS points to an isolated test bus (e.g. dbus-run-session).
    if std::env::var_os("BETTER_TRAYER_TEST_DBUS").is_none() {
        eprintln!("skipping live dbus test (set BETTER_TRAYER_TEST_DBUS=1 under dbus-run-session)");
        return;
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    let service = SniService::start(tx).await.expect("start SNI watcher");

    let client_conn = Connection::session().await.expect("client dbus conn");
    let clicked = Arc::new(AtomicI32::new(0));
    client_conn
        .object_server()
        .at("/StatusNotifierItem", MockItem)
        .await
        .unwrap();
    client_conn
        .object_server()
        .at(
            "/Menu",
            MockMenu {
                clicked: Arc::clone(&clicked),
            },
        )
        .await
        .unwrap();

    let watcher = zbus::Proxy::new(
        &client_conn,
        "org.kde.StatusNotifierWatcher",
        "/StatusNotifierWatcher",
        "org.kde.StatusNotifierWatcher",
    )
    .await
    .unwrap();
    let _: () = watcher
        .call("RegisterStatusNotifierItem", &("/StatusNotifierItem",))
        .await
        .unwrap();

    let ev = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .expect("timely SNI event")
        .expect("channel open");
    let SniEvent::ItemUpserted(item) = ev else {
        panic!("expected ItemUpserted");
    };
    assert_eq!(item.key.as_str(), "mock-tts");
    assert_eq!(item.name, "Mock Kokoro TTS");
    assert_eq!(item.menu_path.as_deref(), Some("/Menu"));

    let mut cache = IconCache::new();
    let menu = fetch_menu(service.connection(), &item.bus_name, "/Menu", &mut cache)
        .await
        .expect("fetch dbusmenu");
    assert_eq!(menu.items.len(), 1);
    assert_eq!(menu.items[0].id, 42);
    assert_eq!(menu.items[0].label, "Speak");

    activate_menu_item(service.connection(), &item.bus_name, "/Menu", 42)
        .await
        .expect("activate menu item");
    assert_eq!(clicked.load(Ordering::SeqCst), 42);
}
