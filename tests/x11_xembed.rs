use std::process::{Command, Stdio};
use std::time::Duration;

use better_trayer::protocol::xembed::{TraySelectionMode, XEmbedHost};
use better_trayer::ui::contract::RectI32;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ClientMessageData, ClientMessageEvent, ConnectionExt, CreateWindowAux, EventMask, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as WrapperExt;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end Xvfb scenario: dock, reparent, teardown, adopt"
)]
fn xembed_docks_reparents_and_releases_cleanly_on_xvfb() {
    let display = ":97";
    let Ok(mut xvfb) = Command::new("Xvfb")
        .args([display, "-screen", "0", "800x600x24"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        eprintln!("skipping Xvfb test: Xvfb not available");
        return;
    };
    std::thread::sleep(Duration::from_millis(350));

    let res = std::panic::catch_unwind(|| {
        let (conn, screen_num) = RustConnection::connect(Some(display)).expect("connect Xvfb");
        let mut host = XEmbedHost::acquire(&conn, screen_num, TraySelectionMode::Strict)
            .expect("acquire _NET_SYSTEM_TRAY_S0");

        // Strict acquisition while already owned must return an actionable error.
        assert!(XEmbedHost::acquire(&conn, screen_num, TraySelectionMode::Strict).is_err());

        let (client_conn, c_screen) = RustConnection::connect(Some(display)).expect("client conn");
        let root = client_conn.setup().roots[c_screen].root;
        let icon_win = client_conn.generate_id().unwrap();
        client_conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                icon_win,
                root,
                0,
                0,
                16,
                16,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new(),
            )
            .unwrap();

        // Real XEmbed clients advertise themselves with an `_XEMBED_INFO` property.
        let xembed_info_atom = client_conn
            .intern_atom(false, b"_XEMBED_INFO")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        client_conn
            .change_property32(
                x11rb::protocol::xproto::PropMode::REPLACE,
                icon_win,
                xembed_info_atom,
                x11rb::protocol::xproto::AtomEnum::CARDINAL,
                &[0, 1], // version 0, XEMBED_MAPPED
            )
            .unwrap();

        let opcode_atom = client_conn
            .intern_atom(false, b"_NET_SYSTEM_TRAY_OPCODE")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        let msg = ClientMessageEvent {
            response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: host.selection_window(),
            type_: opcode_atom,
            data: ClientMessageData::from([0u32, 0, icon_win, 0, 0]),
        };
        client_conn
            .send_event(false, host.selection_window(), EventMask::NO_EVENT, msg)
            .unwrap();
        client_conn.flush().unwrap();

        let docked = host
            .poll_dock_for_test(&conn, Duration::from_secs(2))
            .expect("docked");
        assert_eq!(docked.window, icon_win);
        assert_eq!(host.window_for_key(&docked.key), Some(icon_win));

        // Verify reparenting into a slot and back to parking does not destroy the child.
        host.reparent_to_slot(
            &conn,
            icon_win,
            host.parking_window(),
            RectI32::new(10, 10, 16, 16),
            false,
        )
        .unwrap();
        host.park_window(&conn, icon_win).unwrap();

        // A second tray host must adopt the already-docked icon from the tree
        // (XEmbed clients only ever send SYSTEM_TRAY_REQUEST_DOCK once).
        host.release_all_to_root(&conn).expect("release to root");
        let tree = client_conn.query_tree(icon_win).unwrap().reply().unwrap();
        assert_eq!(
            tree.parent, root,
            "client icon must survive teardown reparented to root"
        );

        let mut replacement =
            XEmbedHost::acquire(&conn, screen_num, TraySelectionMode::Strict).unwrap();
        let adopted = replacement
            .adopt_existing_xembed_windows(&conn)
            .expect("adoption scan");
        assert_eq!(adopted.len(), 1, "the surviving icon must be adopted");
        assert_eq!(adopted[0].window, icon_win);
        let tree_after = client_conn.query_tree(icon_win).unwrap().reply().unwrap();
        assert_eq!(
            tree_after.parent,
            replacement.parking_window(),
            "adopted icon must be parked inside the new host"
        );
    });

    let _ = xvfb.kill();
    let _ = xvfb.wait();
    if let Err(payload) = res {
        std::panic::resume_unwind(payload);
    }
}
