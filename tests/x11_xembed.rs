use std::process::{Command, Stdio};
use std::time::Duration;

use better_trayer::protocol::xembed::{TrayClient, TraySelectionMode, XEmbedHost};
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

#[test]
fn put_image_chunks_survive_protocol_limit_on_xvfb() {
    let display = ":98";
    let Ok(mut xvfb) = Command::new("Xvfb")
        .args([display, "-screen", "0", "1280x1024x24"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        eprintln!("skipping Xvfb test: Xvfb not available");
        return;
    };
    std::thread::sleep(Duration::from_millis(350));

    let res = std::panic::catch_unwind(|| {
        use better_trayer::platform::x11::present_pixmap;
        use x11rb::protocol::xproto::CreateGCAux;

        let (conn, screen_num) = RustConnection::connect(Some(display)).expect("connect Xvfb");
        let root = conn.setup().roots[screen_num].root;

        // A 400x500 surface is ~800 KB of 32bpp data: far above the 262 KB X11 request cap.
        let mut pixmap = tiny_skia::Pixmap::new(400, 500).expect("pixmap");
        pixmap.fill(tiny_skia::Color::from_rgba8(0x10, 0x10, 0x14, 0xFF));
        let marker_paint = tiny_skia::Paint {
            shader: tiny_skia::Shader::SolidColor(tiny_skia::Color::from_rgba8(
                0x3e, 0xa7, 0xd0, 0xff,
            )),
            ..tiny_skia::Paint::default()
        };
        for y in 496u16..500 {
            for x in 0..400u32 {
                pixmap.fill_rect(
                    tiny_skia::Rect::from_xywh(
                        f32::from(u16::try_from(x).unwrap()),
                        f32::from(y),
                        1.0,
                        1.0,
                    )
                    .unwrap(),
                    &marker_paint,
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
        }

        let win = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            root,
            0,
            0,
            400,
            500,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap();
        let gc = conn.generate_id().unwrap();
        conn.create_gc(gc, win, &CreateGCAux::new()).unwrap();
        // GetImage requires a mapped window; requests are processed in order by the server.
        conn.map_window(win).unwrap();

        present_pixmap(
            &conn,
            win,
            gc,
            conn.setup().roots[screen_num].root_depth,
            &pixmap,
        )
        .expect("chunked put_image");
        conn.flush().unwrap();

        // Read back the final row band; content proves every chunk reached the server.
        let reply = conn
            .get_image(
                x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
                win,
                0,
                496,
                400,
                4,
                u32::MAX,
            )
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(reply.data.len(), 400 * 4 * 4);
        // Marker #3ea7d0 opaque arrives byte-for-byte as sent (little-endian B,G,R,A on Xvfb).
        assert_eq!(reply.data[0..4], [0xd0, 0xa7, 0x3e, 0xff]);
        assert_eq!(
            reply.data[(399 * 4)..(399 * 4 + 4)],
            [0xd0, 0xa7, 0x3e, 0xff]
        );
    });

    let _ = xvfb.kill();
    let _ = xvfb.wait();
    if let Err(payload) = res {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn tray_client_docks_into_host_on_xvfb() {
    let display = ":99";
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
        let root = conn.setup().roots[screen_num].root;
        let mut host =
            XEmbedHost::acquire(&conn, screen_num, TraySelectionMode::Strict).expect("acquire");
        let argb = host.argb_visual();

        // Dock like an ordinary tray app (desk-buddy / copyq style).
        let client = TrayClient::dock(&conn, screen_num, root, argb).expect("dock into host");
        let docked = host
            .poll_dock_for_test(&conn, Duration::from_secs(2))
            .expect("host processed the dock request");
        assert_eq!(docked.window, client.window);

        // The owner must have embedded our icon window into its parking surface.
        let tree = conn.query_tree(client.window).unwrap().reply().unwrap();
        assert_eq!(
            tree.parent,
            host.parking_window(),
            "embedded icon must live inside the tray owner's window"
        );
    });

    let _ = xvfb.kill();
    let _ = xvfb.wait();
    if let Err(payload) = res {
        std::panic::resume_unwind(payload);
    }
}
