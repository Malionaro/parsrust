//! Regression tests: one test per real error hit during development.
//! Each test names the failure it guards against.

use parsrust::capture::{FrameSource, RawFrame, TestPatternSource};
use parsrust::codec::{nal_is_idr, VideoDecoder, VideoEncoder};
use parsrust::display::{content_rect, map_keycode, sidebar_layout, todo_index_at};
use parsrust::input_host::enigo_key;
use parsrust::protocol::{
    fragment, write_msg, ControlMsg, InputEvent, MouseBtn, MsgReader, RemoteKey,
    VideoPacket, MAX_FRAME_BYTES, MAX_FRAGS_PER_FRAME,
};
use parsrust::protocol::Reassembler;
use parsrust::todo::TodoList;
use std::io::Cursor;

// --- Error: encoder broke / produced garbage after a resolution change
//     (openh264 cannot switch resolutions dynamically; encoder must be rebuilt). ---
#[test]
fn encoder_rebuild_on_dimension_change() {
    let mut src = TestPatternSource::new(128, 96);
    let f1 = src.next_frame(false).unwrap().unwrap();
    let mut enc = VideoEncoder::new(2_000_000, 30).unwrap();
    let (b1, k1) = enc.encode(&f1).unwrap();
    assert!(k1);

    // Same encoder, different size: must rebuild internally and emit a keyframe.
    let f2 = RawFrame::new(64, 64, vec![200u8; 64 * 64 * 4]);
    let (b2, k2) = enc.encode(&f2).unwrap();
    assert!(!b2.is_empty());
    assert!(k2, "frame after dimension change must be a keyframe");

    let mut dec = VideoDecoder::new().unwrap();
    let o1 = dec.decode(&b1).expect("decode 128x96");
    assert_eq!((o1.width, o1.height), (128, 96));
    let o2 = dec.decode(&b2).expect("decode resized 64x64");
    assert_eq!((o2.width, o2.height), (64, 64));
}

// --- Error: capture reported negotiated dims but produced different-sized frames
//     (Welcome dims vs. actual frame dims diverged). Source evens + caches. ---
#[test]
fn capture_dims_are_even_and_consistent() {
    let mut src = TestPatternSource::new(641, 481);
    let f = src.next_frame(false).unwrap().unwrap();
    assert_eq!((src.width(), src.height()), (640, 480));
    assert_eq!((f.width, f.height), (640, 480));
    // Encoder would panic on odd dims via YUVBuffer::new: direct encode must work.
    let mut enc = VideoEncoder::new(1_000_000, 30).unwrap();
    assert!(enc.encode(&f).is_ok());
}

// --- Error: P-frame decoded without its reference frame (selftest order bug). ---
#[test]
fn p_frame_chain_decodes_in_order() {
    let mut src = TestPatternSource::new(128, 96);
    let mut enc = VideoEncoder::new(2_000_000, 30).unwrap();
    let mut dec = VideoDecoder::new().unwrap();
    for _ in 0..3 {
        let f = src.next_frame(false).unwrap().unwrap();
        let (bytes, _) = enc.encode(&f).unwrap();
        let out = dec.decode(&bytes).expect("every frame in the chain must decode");
        assert_eq!((out.width, out.height), (128, 96));
    }
}

// --- Errors: reassembler accepted wrong session, P-frames before IDR,
//     and unbounded frag_count allocations (DoS caps). ---
#[test]
fn reassembler_session_gate_and_caps() {
    let session = 7u32;
    let mut r = Reassembler::with_session(session);
    let wires = fragment(session, 1, 0, 64, 64, true, b"frame-one-data");
    // Wrong session: dropped.
    let mut wrong = VideoPacket::decode(&wires[0]).unwrap();
    wrong.session_id = 1234;
    assert!(r.push(wrong).is_none());
    // Absurd fragment count: dropped, not allocated.
    let mut evil = VideoPacket::decode(&wires[0]).unwrap();
    evil.frag_count = MAX_FRAGS_PER_FRAME as u16 + 100;
    evil.frag_idx = 0;
    assert!(r.push(evil).is_none());
    // Real IDR completes.
    let mut done = None;
    for w in &wires {
        done = r.push(VideoPacket::decode(w).unwrap()).or(done);
    }
    assert_eq!(done.expect("IDR completes").data, b"frame-one-data");
}

#[test]
fn reassembler_drops_p_frames_until_keyframe() {
    let mut r = Reassembler::new();
    let wires = fragment(0, 5, 0, 64, 64, false, b"pframe");
    for w in &wires {
        assert!(r.push(VideoPacket::decode(w).unwrap()).is_none());
    }
    assert!(r.awaiting_keyframe());
}

// --- Error: fragment() overflowed u16 count / emitted undecodable giant frames. ---
#[test]
fn fragment_rejects_oversized_frames() {
    let huge = vec![0u8; MAX_FRAME_BYTES + 1];
    assert!(fragment(0, 1, 0, 64, 64, true, &huge).is_empty());
    let ok = vec![0u8; MAX_FRAME_BYTES];
    assert!(!fragment(0, 1, 0, 64, 64, true, &ok).is_empty());
}

// --- Error: truncated packets / lying payload_len were accepted. ---
#[test]
fn packet_decode_rejects_truncated_and_lying_lengths() {
    let p = VideoPacket {
        frame_id: 1, timestamp_ms: 0, frag_idx: 0, frag_count: 1,
        width: 64, height: 64, keyframe: true, fec_parity: false, session_id: 3,
        payload: b"hello".to_vec(),
    };
    let bytes = p.encode();
    assert_eq!(VideoPacket::decode(&bytes[..bytes.len() - 2]), None);
    let mut lying = bytes.clone();
    lying[26] = 0xFF; // payload_len low byte -> far larger than actual
    assert_eq!(VideoPacket::decode(&lying), None);
    let mut bad_magic = bytes;
    bad_magic[1] = 0;
    assert_eq!(VideoPacket::decode(&bad_magic), None);
}

// --- Error: EOF and parse errors looked identical (both None) + unbounded lines. ---
#[test]
fn msg_reader_distinguishes_eof_parse_and_oversize() {
    // EOF at a message boundary.
    let mut r = MsgReader::new(Cursor::new(Vec::<u8>::new()));
    assert!(matches!(r.read_msg_result().unwrap(), None));
    // Garbage JSON: Err, not silent None.
    let mut r = MsgReader::new(Cursor::new(b"this is not json\n".to_vec()));
    assert!(r.read_msg_result().is_err());
    // Oversized line: Err.
    let mut r = MsgReader::new(Cursor::new(vec![b'x'; 70_000]));
    assert!(r.read_msg_result().is_err());
    // Valid roundtrip of an input event.
    let msg = ControlMsg::Input { event: InputEvent::MouseMove { x: 0.25, y: 0.75 } };
    let line = format!("{}\n", serde_json::to_string(&msg).unwrap());
    let mut r = MsgReader::new(Cursor::new(line.into_bytes()));
    assert_eq!(format!("{:?}", r.read_msg_result().unwrap()), format!("{:?}", Some(msg)));
}

// --- Error: control roundtrip over a real socket (flush/nodelay/wiring). ---
#[test]
fn control_roundtrip_over_tcp_loopback() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut client = std::net::TcpStream::connect(addr).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    write_msg(&mut client, &ControlMsg::RequestKeyframe).unwrap();
    write_msg(&mut server, &ControlMsg::Input {
        event: InputEvent::Key { key: RemoteKey::W, pressed: true },
    }).unwrap();
    write_msg(&mut server, &ControlMsg::Input {
        event: InputEvent::MouseButton { button: MouseBtn::Left, pressed: true, x: 0.5, y: 0.5 },
    }).unwrap();
    let mut rc = MsgReader::new(client);
    assert!(matches!(rc.read_msg(), Some(ControlMsg::Input { .. })));
    assert!(matches!(rc.read_msg(), Some(ControlMsg::Input { .. })));
    let mut rs = MsgReader::new(server);
    assert!(matches!(rs.read_msg(), Some(ControlMsg::RequestKeyframe)));
}

// --- Errors: key mapping compile/API breaks (enigo PageUp name, winit
//     SuperLeft, PhysicalKey wrapper). Every RemoteKey must map somewhere. ---
#[test]
fn every_remote_key_maps_to_enigo() {
    use RemoteKey as R;
    let all = [
        R::A, R::B, R::C, R::D, R::E, R::F, R::G, R::H, R::I, R::J, R::K, R::L, R::M,
        R::N, R::O, R::P, R::Q, R::R, R::S, R::T, R::U, R::V, R::W, R::X, R::Y, R::Z,
        R::Num0, R::Num1, R::Num2, R::Num3, R::Num4, R::Num5, R::Num6, R::Num7, R::Num8, R::Num9,
        R::F1, R::F2, R::F3, R::F4, R::F5, R::F6, R::F7, R::F8, R::F9, R::F10, R::F11, R::F12,
        R::Enter, R::Escape, R::Backspace, R::Delete, R::Insert, R::Home, R::End,
        R::PageUp, R::PageDown, R::ArrowUp, R::ArrowDown, R::ArrowLeft, R::ArrowRight,
        R::ControlLeft, R::ControlRight, R::AltLeft, R::AltRight, R::ShiftLeft,
        R::ShiftRight, R::MetaLeft, R::MetaRight, R::Space, R::Tab, R::CapsLock,
        R::Minus, R::Equal, R::BracketLeft, R::BracketRight, R::Semicolon, R::Quote,
        R::Backslash, R::Comma, R::Period, R::Slash, R::Backquote,
    ];
    for k in all {
        assert!(enigo_key(k).is_some(), "no enigo mapping for {k:?}");
    }
}

#[test]
fn winit_keycode_mapping_samples() {
    use winit::keyboard::KeyCode as K;
    assert_eq!(map_keycode(K::KeyW), Some(RemoteKey::W));
    assert_eq!(map_keycode(K::Digit1), Some(RemoteKey::Num1));
    assert_eq!(map_keycode(K::Enter), Some(RemoteKey::Enter));
    // winit calls them SuperLeft/SuperRight (spec: MetaLeft/MetaRight).
    assert_eq!(map_keycode(K::SuperLeft), Some(RemoteKey::MetaLeft));
    assert_eq!(map_keycode(K::ArrowUp), Some(RemoteKey::ArrowUp));
    assert_eq!(map_keycode(K::F5), Some(RemoteKey::F5));
}

// --- Errors: sidebar hitbox wrong at scale_factor != 1.0 / in narrow windows,
//     and 0x0-window layout panic risk. ---
#[test]
fn sidebar_layout_across_scales_and_sizes() {
    // Scale 1.0: nominal 300px sidebar.
    let (l, sw) = sidebar_layout(1920, 1.0);
    assert_eq!(l.sidebar_w, 300);
    assert_eq!(sw, 1920 - 300);
    // Scale 2.0: physical 600px (Advisor acceptance case).
    let (l, sw) = sidebar_layout(1920, 2.0);
    assert_eq!(l.sidebar_w, 600);
    assert_eq!(sw, 1320);
    assert!(l.row_h >= 28, "rows must stay clickable: {}", l.row_h);
    assert_eq!(todo_index_at(1500.0, l.list_top as f64, 1920, 2.0), Some(0));
    // 0x0 minimized window: no panic, no sidebar.
    let (l0, sw0) = sidebar_layout(0, 1.0);
    assert_eq!((l0.sidebar_w, sw0), (0, 0));
    assert_eq!(content_rect(0, 0, 1280, 720), (0, 0, 0, 0));
}

// --- Error: todo toggle did not survive a restart (persistence). ---
#[test]
fn todo_toggle_persists_and_markdown_renders() {
    let unique = format!(
        "parsrust-regression-todo-{}.json",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let path = std::env::temp_dir().join(unique);
    let mut list = TodoList::seeded();
    // Seeded item 0 starts done=true; toggle item 1 so exactly one [x] appears.
    let second = list.items[1].id;
    list.toggle(second);
    list.save(&path).unwrap();
    let mut loaded = TodoList::load(&path).unwrap();
    assert_eq!(loaded.items[1].done, list.items[1].done);
    assert!(loaded.render_markdown().contains("[x]"));
    assert!(!loaded.toggle(999_999), "unknown id must not toggle");
    assert!(!loaded.toggle_index(999_999), "out-of-range index must not toggle");
    let _ = std::fs::remove_file(path);
}

// --- Error: Windows accepted sockets inherit the listener's non-blocking mode,
//     so the host session died with WSAEWOULDBLOCK after the first frame.
//     This drives the real run_host accept loop and asserts the session
//     socket blocks (read waits) instead of erroring instantly. ---
#[test]
fn host_accepted_socket_is_blocking_not_wouldblock() {
    use parsrust::host::{run_host, HostConfig};
    use std::io::Write as _;
    // Pick a free port, then hand it to the host.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    std::thread::spawn(move || {
        let _ = run_host(HostConfig {
            listen: format!("127.0.0.1:{port}"),
            pin: "123456".into(),
            auto_accept: true,
            fps: 15,
            bitrate_mbps: 5,
            test_pattern: true,
            max_width: 0,
            monitor_index: None,
            no_pin: false,
            all_monitors: false,
            seconds: 3,
            audio: false,
            capture: "xcap".into(),
            discovery: false,
            pin_lockout_secs: 60,
            encoder: "openh264".into(),
            proto_v2: false,
            allow_cleartext_v1: false,
            gamepad: false,
            relay: None,
            relay_code: None,
        });
    });
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let udp_port = udp.local_addr().unwrap().port();
    // Connect with retries until the host thread is listening.
    let mut tcp = None;
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_secs(5) {
        match std::net::TcpStream::connect(format!("127.0.0.1:{port}")) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    let mut tcp = tcp.expect("host must accept");
    tcp.set_nodelay(true).ok();
    let hello = ControlMsg::Hello { pin: "123456".into(), udp_port, fps: 15, bitrate_mbps: 5, audio: false, version: 1 };
    write_msg(&mut tcp, &hello).unwrap();
    tcp.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
    let mut reader = MsgReader::new(tcp.try_clone().unwrap());
    match reader.read_msg() {
        Some(ControlMsg::Welcome { width, height, .. }) => {
            assert_eq!((width, height), (1280, 720));
        }
        other => panic!("expected Welcome, got {other:?}"),
    }
    // No further control message is coming soon: a blocking read must WAIT
    // (client timeout 400ms) instead of returning WouldBlock instantly.
    tcp.set_read_timeout(Some(std::time::Duration::from_millis(400))).ok();
    // NOTE: reader owns a clone; set timeout via a fresh clone handle is not
    // possible post-move, so measure on the reader's socket through tcp clone:
    // both handles share the same socket, so the timeout applies.
    let start = std::time::Instant::now();
    let res = reader.read_msg_result();
    let elapsed = start.elapsed();
    match res {
        Ok(None) => panic!("EOF: session socket was closed (wouldblock regression)"),
        Ok(Some(_)) => { /* a Stats message arrived - also fine, not instant */ }
        Err(e) => {
            assert!(
                elapsed >= std::time::Duration::from_millis(200),
                "read returned after {elapsed:?} instead of blocking (nonblocking inheritance?)"
            );
            let _ = e;
        }
    }
    let _ = tcp.write_all(&[]);
}

// --- Issue #1 minimal package: 5 wrong PINs lock the PIN for a configured
//     duration (even the correct PIN is refused), then it rotates. Drives the
//     real run_host with a 2 s lockout over loopback TCP. ---
#[test]
fn pin_lockout_blocks_then_rotates() {
    use parsrust::host::{run_host, HostConfig};
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    std::thread::spawn(move || {
        let _ = run_host(HostConfig {
            listen: format!("127.0.0.1:{port}"),
            pin: "123456".into(),
            auto_accept: true,
            fps: 15,
            bitrate_mbps: 5,
            test_pattern: true,
            max_width: 0,
            monitor_index: None,
            no_pin: false,
            all_monitors: false,
            seconds: 12,
            audio: false,
            capture: "xcap".into(),
            discovery: false,
            pin_lockout_secs: 2,
            encoder: "openh264".into(),
            proto_v2: false,
            allow_cleartext_v1: false,
            gamepad: false,
            relay: None,
            relay_code: None,
        });
    });
    fn try_pin(port: u16, pin: &str) -> String {
        // Connect (retry while the host thread starts), send Hello, return
        // the Reject message or "welcome".
        let mut stream = None;
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_secs(5) {
            match std::net::TcpStream::connect(format!("127.0.0.1:{port}")) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
        let mut stream = stream.expect("host must listen");
        stream.set_nodelay(true).ok();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .ok();
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let udp_port = udp.local_addr().unwrap().port();
        write_msg(
            &mut stream,
            &ControlMsg::Hello {
                pin: pin.to_string(),
                udp_port,
                fps: 15,
                bitrate_mbps: 5,
                audio: false,
                version: 1,
            },
        )
        .unwrap();
        let mut reader = MsgReader::new(stream);
        match reader.read_msg() {
            Some(ControlMsg::Reject { message }) => message,
            Some(ControlMsg::Welcome { .. }) => "welcome".to_string(),
            other => format!("unexpected: {other:?}"),
        }
    }
    for _ in 0..5 {
        assert_eq!(try_pin(port, "000000"), "Falsche PIN");
    }
    // 6th attempt with the CORRECT pin: locked.
    let locked_msg = try_pin(port, "123456");
    assert!(locked_msg.contains("gesperrt"), "expected lockout, got: {locked_msg}");
    // After lockout expiry the PIN has rotated: old pin is simply wrong.
    std::thread::sleep(std::time::Duration::from_millis(2200));
    assert_eq!(try_pin(port, "123456"), "Falsche PIN");
}

// --- Errors (Advisor re-audit P0): sidebar clamp panicked at widths
//     520..=539 (win_w/3 < 180 minimum), blank-line recursion in
//     read_msg_result, and non-constant-time PIN compare. ---
#[test]
fn sidebar_layout_no_panic_at_boundary_widths() {
    for w in [520u32, 530, 539, 540, 559, 560, 561, 600] {
        let (l, stream_w) = sidebar_layout(w, 1.0);
        assert_eq!(l.sidebar_w + stream_w, w, "width {w}");
        if w < 560 {
            assert_eq!(l.sidebar_w, 0, "width {w} must have no sidebar");
        } else {
            assert!(l.sidebar_w >= 180, "width {w} sidebar too small: {}", l.sidebar_w);
        }
        // Hit-testing must never panic either.
        let _ = todo_index_at(w as f64, 100.0, w, 1.0);
        let _ = todo_index_at(w as f64, 100.0, w, 2.0);
    }
}

#[test]
fn msg_reader_survives_blank_line_flood() {
    // 20k blank lines used to recurse once per line (stack growth).
    let mut data = "\n".repeat(20_000);
    let msg = ControlMsg::RequestKeyframe;
    data.push_str(&serde_json::to_string(&msg).unwrap());
    data.push('\n');
    let mut r = MsgReader::new(Cursor::new(data.into_bytes()));
    assert!(matches!(r.read_msg_result().unwrap(), Some(ControlMsg::RequestKeyframe)));
}

#[test]
fn pin_compare_is_exact() {
    use parsrust::host::constant_time_eq;
    assert!(constant_time_eq("482910", "482910"));
    assert!(constant_time_eq("", ""));
    assert!(!constant_time_eq("482910", "482911"));
    assert!(!constant_time_eq("482910", "48291"));
    assert!(!constant_time_eq("482910", "0482910"));
}

// --- Issue #6 FEC evidence (deterministic): drop fragment 3 of every frame.
//     With parity, every frame must complete byte-identical; without parity
//     packets, frames missing fragment 3 never complete. (The earlier RNG
//     variant was flaky: 7 vs 7 completed at 15% loss on tiny frames.) ---
#[test]
fn fec_recovers_more_frames_under_simulated_loss() {
    use parsrust::protocol::VideoPacket as VP;
    // Incompressible pseudo-random frame payloads: 25_000 B = 21 fragments
    // (groups of 10 + 10 + 1) per frame, all marked keyframe so the
    // reassembler gate opens on the first completed frame.
    let mut state: u32 = 999;
    let mut next_byte = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        (state >> 24) as u8
    };
    let frames: Vec<Vec<u8>> = (0..6)
        .map(|_| (0..25_000).map(|_| next_byte()).collect())
        .collect();
    let mut wires_all: Vec<Vec<u8>> = Vec::new();
    for (i, data) in frames.iter().enumerate() {
        wires_all.extend(fragment(42, i as u32 + 1, i as u64 * 33, 320, 180, true, data));
    }
    fn run(wires: &[Vec<u8>], with_fec: bool) -> Vec<Vec<u8>> {
        let mut r = Reassembler::with_session(42);
        let mut completed = Vec::new();
        for wire in wires {
            let pkt = VP::decode(wire).unwrap();
            if !with_fec && pkt.fec_parity {
                continue;
            }
            if !pkt.fec_parity && pkt.frag_idx == 3 {
                continue; // deterministic single loss per frame (group 0)
            }
            if let Some(done) = r.push(pkt) {
                completed.push(done.data);
            }
        }
        completed
    }
    let with_fec = run(&wires_all, true);
    let without = run(&wires_all, false);
    assert_eq!(with_fec, frames, "FEC must recover every frame byte-identical");
    assert_eq!(without.len(), 0, "no frame completes without the lost fragment");
}

// --- Issue #7 wire shape: relative-motion events must serialize with the
//     documented kinds so host/client builds interoperate. ---
#[test]
fn relative_mouse_events_wire_shape() {
    let rel = serde_json::to_string(&InputEvent::MouseRelative { dx: -120, dy: 45 }).unwrap();
    assert!(rel.contains("\"kind\":\"mouse_relative\""), "{rel}");
    assert!(rel.contains("\"dx\":-120") && rel.contains("\"dy\":45"), "{rel}");
    let btn = serde_json::to_string(&InputEvent::MouseButtonRel {
        button: MouseBtn::Left,
        pressed: true,
    })
    .unwrap();
    assert!(btn.contains("\"kind\":\"mouse_button_rel\""), "{btn}");
    // Wholesale ControlMsg roundtrip through the line reader.
    let msg = ControlMsg::Input { event: InputEvent::MouseRelative { dx: 7, dy: -2 } };
    let line = format!("{}\n", serde_json::to_string(&msg).unwrap());
    let mut r = MsgReader::new(Cursor::new(line.into_bytes()));
    assert!(matches!(
        r.read_msg(),
        Some(ControlMsg::Input { event: InputEvent::MouseRelative { dx: 7, dy: -2 } })
    ));
}

// --- Issue #9 wire shape: cursor updates (custom bitmap + icon fallback)
//     roundtrip through ControlMsg JSON. ---
#[test]
fn cursor_message_wire_shape() {
    use parsrust::protocol::CursorShape;
    let msg = ControlMsg::Cursor {
        visible: true,
        shape: CursorShape::Custom {
            id: 42,
            w: 2,
            h: 2,
            hotspot_x: 1,
            hotspot_y: 0,
            rgba_b64: "AAAA/wAAAP8AAAAA".to_string(),
        },
    };
    let line = format!("{}\n", serde_json::to_string(&msg).unwrap());
    assert!(line.contains("\"type\":\"cursor\""), "{line}");
    let mut r = MsgReader::new(Cursor::new(line.into_bytes()));
    match r.read_msg() {
        Some(ControlMsg::Cursor { visible: true, shape: CursorShape::Custom { id: 42, w: 2, .. } }) => {}
        other => panic!("unexpected roundtrip: {other:?}"),
    }
    let hidden = ControlMsg::Cursor {
        visible: false,
        shape: CursorShape::Icon { icon: "default".to_string() },
    };
    let s = serde_json::to_string(&hidden).unwrap();
    assert!(s.contains("\"visible\":false"), "{s}");
}

// --- Error: IDR detection used the wrong NAL type/base. ---
#[test]
fn nal_idr_detection_cases() {
    assert!(nal_is_idr(&[0, 0, 0, 1, 0x65, 9, 9]));
    assert!(!nal_is_idr(&[0, 0, 0, 1, 0x41, 9, 9]));
    assert!(!nal_is_idr(&[]));
    assert!(!nal_is_idr(&[0, 0, 1]));
}

// --- Error: When a host is busy, it sends a plaintext JSON Reject line before
//     the Noise handshake; reading `{"` as u16 BE yielded "31522 Byte > Cap 2048". ---
#[test]
fn read_len_prefixed_decodes_plaintext_json_reject() {
    use std::io::Write as _;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let _ = s.write_all(b"{\"type\":\"reject\",\"message\":\"Host ist bereits mit einem Client verbunden (busy)\"}\n");
            let _ = s.flush();
        }
    });
    let mut client = std::net::TcpStream::connect(addr).unwrap();
    let err = parsrust::crypto::read_len_prefixed(&mut client, 2048).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("Host ist bereits mit einem Client verbunden (busy)"), "unexpected error: {msg}");
    assert!(!msg.contains("31522"), "raw length leaked: {msg}");
}
