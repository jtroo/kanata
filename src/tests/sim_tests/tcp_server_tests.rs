use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender};
use std::thread::sleep;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use kanata_tcp_protocol::{
    CHORD_RESOLVED, CONFIG_FILE_RELOAD, ClientMessage, HOLD_ACTIVATED, KEY_INPUT, LAYER_CHANGE,
    LiveKeyAction, MESSAGE_PUSH, ServerMessage, TAP_ACTIVATED, TAP_DANCE_RESOLVED,
};

use crate::{Kanata, TcpServer};

#[test]
fn tap_hold_notifications_explain_the_decision() {
    use super::{KeyEvent, KeyValue, SimTransform, str_to_oscode};
    let _lk = crate::tests::cfg_parse_guard();

    // Feed one input every 10 ms and check both the notification and the actual output.
    #[rustfmt::skip]
    let cases = [
        ("tap-hold 0 200 a lctl", "d:a u:a", "release-before-timeout", 10, TAP_ACTIVATED),
        ("tap-hold-order 200 0 a lctl", "d:a d:j u:j", "release-order", 20, HOLD_ACTIVATED),
        ("tap-hold-order 200 0 a lctl", "d:a d:j u:a", "release-before-timeout", 20, TAP_ACTIVATED),
        ("tap-hold-order 200 50 a lctl", "d:a d:j u:j u:a", "release-before-timeout", 30, TAP_ACTIVATED),
        ("tap-hold 0 25 a lctl", "d:a", "timeout", 25, HOLD_ACTIVATED),
        ("tap-hold-press 0 200 a lctl", "d:a d:j", "other-key-press", 10, HOLD_ACTIVATED),
        ("tap-hold-release 0 200 a lctl", "d:a d:j u:j", "permissive-hold", 20, HOLD_ACTIVATED),
        ("tap-hold-keys 0 200 a lctl (tap-on-press s)", "d:a d:s", "custom-tap-keys", 10, TAP_ACTIVATED),
        ("tap-hold-keys 0 200 a lctl (hold-on-press j)", "d:a d:j", "custom-hold", 10, HOLD_ACTIVATED),
        ("tap-hold-release-keys 0 200 a lctl (s)", "d:a d:s", "custom-tap-keys", 10, TAP_ACTIVATED),
        ("tap-hold-release-tap-keys-release 0 200 a lctl (s) (j)", "d:a d:s", "custom-release-trigger", 10, TAP_ACTIVATED),
        ("tap-hold-release-tap-keys-release 0 200 a lctl (s) (j)", "d:a d:j u:j", "custom-release-trigger", 20, TAP_ACTIVATED),
        ("tap-hold-opposite-hand 200 a lctl (same-hand tap)", "d:a d:s", "same-hand-roll", 10, TAP_ACTIVATED),
        ("tap-hold-opposite-hand 200 a lctl", "d:a d:j", "opposite-hand", 10, HOLD_ACTIVATED),
        ("tap-hold-opposite-hand-release 200 a lctl", "d:a d:j u:j", "opposite-hand", 20, HOLD_ACTIVATED),
        ("tap-hold-opposite-hand 200 a lctl (neutral-keys j) (neutral tap)", "d:a d:j", "neutral-key", 10, TAP_ACTIVATED),
        ("tap-hold-opposite-hand 200 a lctl (unknown-hand hold)", "d:a d:k", "unknown-hand", 10, HOLD_ACTIVATED),
        ("tap-hold 0 200 a lctl (require-prior-idle 150)", "d:s u:s d:a", "prior-idle", 20, TAP_ACTIVATED),
    ];
    for (action, inputs, reason, ms, kind) in cases {
        let cfg = format!(
            "(defcfg danger-tcp-allow-keylogging yes)
            (defhands (left a s) (right j))
            (defsrc a s j k)
            (deflayer base ({action}) s j k)"
        );
        let mut k = Kanata::new_from_str(&cfg, Default::default()).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let tx = Some(tx);
        let mut inputs = inputs.split_whitespace();
        for tick in 0..=ms {
            if tick % 10 == 0
                && let Some(input) = inputs.next()
            {
                let (dir, key) = input.split_once(':').unwrap();
                let value = if dir == "d" {
                    KeyValue::Press
                } else {
                    KeyValue::Release
                };
                k.handle_input_event(&KeyEvent::new(str_to_oscode(key).unwrap(), value))
                    .unwrap();
            }
            k.tick_ms(1, &tx).unwrap();
            if tick < ms {
                assert!(rx.try_recv().is_err(), "early event for {action} at {tick}");
            }
        }
        let event = rx.try_recv().expect(reason);
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            serde_json::json!({(kind): {"key":"a", "reason": reason}}),
            "{action}"
        );
        assert!(rx.try_recv().is_err(), "{action}");
        let output = k.kbd_out.outputs.events.join("\n").to_ascii();
        let key = if kind == HOLD_ACTIVATED { "LCtrl" } else { "A" };
        assert!(output.ends_with(&format!("dn:{key}")), "{action}: {output}");
    }
}

#[test]
fn tap_hold_decisions_are_private_by_default() {
    let _lk = crate::tests::cfg_parse_guard();
    let cfg = "(defsrc a) (deflayer base (tap-hold 0 10 a lctl))";
    let mut k = Kanata::new_from_str(cfg, Default::default()).unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let tx = Some(tx);
    for value in [
        super::KeyValue::Press,
        super::KeyValue::Release,
        super::KeyValue::Press,
    ] {
        k.handle_input_event(&super::KeyEvent::new(
            crate::str_to_oscode("a").unwrap(),
            value,
        ))
        .unwrap();
        k.tick_ms(2, &tx).unwrap();
    }
    k.tick_ms(20, &tx).unwrap();
    assert!(rx.try_recv().is_err());
}

#[test]
fn chord_and_tap_dance_resolutions_report_the_selected_action() {
    use super::{KeyEvent, KeyValue, SimTransform, str_to_oscode};
    use serde_json::json;

    let _lk = crate::tests::cfg_parse_guard();
    let cases = [
        (
            "(defsrc s d) (defchords group 200 (left right) esc)
             (deflayer base (chord group left) (chord group right))",
            "d:s d:d u:d u:s",
            json!({"ChordResolved":{"keys":"d+s","action":"escape"}}),
            "Escape",
        ),
        (
            "(defsrc s d) (deflayer base s d)
             (defchordsv2 (s d) esc 200 all-released ())",
            "d:d d:s u:s u:d",
            json!({"ChordResolved":{"keys":"d+s","action":"escape"}}),
            "Escape",
        ),
        (
            "(defsrc q) (deflayer base (tap-dance 200 (a tab)))",
            "d:q u:q d:q u:q",
            json!({"TapDanceResolved":{"key":"q","tap_count":2,"action":"tab"}}),
            "Tab",
        ),
    ];

    for (config, inputs, expected, output_key) in cases {
        for (permission, enabled) in [("no", false), ("yes", true)] {
            let config = format!(
                "(defcfg concurrent-tap-hold yes danger-tcp-allow-keylogging {permission}) {config}"
            );
            let mut k = Kanata::new_from_str(&config, Default::default()).unwrap();
            let (tx, rx) = std::sync::mpsc::sync_channel(4);
            let tx = Some(tx);
            for input in inputs.split_whitespace() {
                let (direction, key) = input.split_once(':').unwrap();
                let value = if direction == "d" {
                    KeyValue::Press
                } else {
                    KeyValue::Release
                };
                k.handle_input_event(&KeyEvent::new(str_to_oscode(key).unwrap(), value))
                    .unwrap();
                k.tick_ms(10, &tx).unwrap();
            }
            k.tick_ms(210, &tx).unwrap();
            let mut messages = rx.try_iter();
            if enabled {
                let mut actual = serde_json::to_value(messages.next().unwrap()).unwrap();
                let fields = actual.as_object_mut().unwrap().values_mut().next().unwrap();
                assert!(
                    fields
                        .as_object_mut()
                        .unwrap()
                        .remove("t")
                        .unwrap()
                        .is_u64()
                );
                assert_eq!(actual, expected, "{config}");
            }
            assert!(messages.next().is_none(), "{config}");
            let output = k.kbd_out.outputs.events.join("\n").to_ascii();
            assert!(
                output.contains(&format!("dn:{output_key}")),
                "{config}: {output}"
            );
        }
    }
}

fn notification_test_client() -> (
    TcpStream,
    BufReader<TcpStream>,
    SyncSender<ServerMessage>,
    Receiver<crate::oskbd::KeyEvent>,
) {
    notification_test_client_with_cfg(
        "(defcfg danger-tcp-allow-keylogging yes)
         (defsrc a)
         (deflayer base a)",
    )
}

fn notification_test_client_with_cfg(
    cfg: &str,
) -> (
    TcpStream,
    BufReader<TcpStream>,
    SyncSender<ServerMessage>,
    Receiver<crate::oskbd::KeyEvent>,
) {
    let k = Kanata::new_from_str(cfg, Default::default()).expect("failed to parse cfg");
    let address = TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("free port");
    let (wakeup_tx, wakeup_rx) = std::sync::mpsc::sync_channel(100);
    let mut server = TcpServer::new(address, wakeup_tx);
    server.start(Arc::new(Mutex::new(k)));

    let (notification_tx, notification_rx) = std::sync::mpsc::sync_channel(100);
    Kanata::start_notification_loop(notification_rx, server.connections.clone());

    let stream = TcpStream::connect(address).expect("server accepts");
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut initial = String::new();
    reader.read_line(&mut initial).expect("initial message");
    assert!(
        initial.contains("LayerChange"),
        "unexpected message: {initial}"
    );
    (stream, reader, notification_tx, wakeup_rx)
}

fn sync_connection(stream: &mut TcpStream, reader: &mut BufReader<TcpStream>) {
    stream
        .write_all(
            &serde_json::to_vec(&ClientMessage::RequestCurrentLayerName {})
                .expect("serialize current layer request"),
        )
        .expect("send current layer request");
    stream
        .write_all(b"\n")
        .expect("terminate current layer request");

    let mut line = String::new();
    reader.read_line(&mut line).expect("current layer response");
    assert!(
        line.contains("CurrentLayerName"),
        "unexpected response: {line}"
    );
}

fn set_subscriptions(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    options: Vec<&str>,
) {
    let subscribe = ClientMessage::Subscribe(options.into_iter().map(str::to_owned).collect());
    stream
        .write_all(&serde_json::to_vec(&subscribe).expect("serialize subscribe"))
        .expect("send subscribe");
    stream.write_all(b"\n").expect("terminate subscribe");
    sync_connection(stream, reader);
}

fn assert_no_notification(reader: &mut BufReader<TcpStream>) {
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(100)))
        .expect("set read timeout");
    let mut line = String::new();
    let err = reader
        .read_line(&mut line)
        .expect_err("unexpected notification");
    assert!(
        matches!(
            err.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
        "unexpected read error: {err}"
    );
    reader
        .get_ref()
        .set_read_timeout(None)
        .expect("clear read timeout");
}

#[test]
fn disconnected_clients_are_removed_from_connections() {
    let _lk = crate::tests::cfg_parse_guard();
    let k = Kanata::new_from_str("(defsrc a)(deflayer base a)", Default::default())
        .expect("failed to parse cfg");
    let address = TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("free port");
    let (tx, _rx) = std::sync::mpsc::sync_channel(100);
    let mut server = TcpServer::new(address, tx);
    server.start(Arc::new(Mutex::new(k)));

    for _ in 0..20 {
        let stream = TcpStream::connect(address).expect("server accepts");
        // The server writes the initial LayerChange before registering the client.
        let mut line = String::new();
        BufReader::new(&stream)
            .read_line(&mut line)
            .expect("initial message");
        assert!(line.contains("LayerChange"), "unexpected message: {line}");
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    while !server.connections.lock().is_empty() {
        assert!(
            Instant::now() < deadline,
            "{} closed clients still registered",
            server.connections.lock().len()
        );
        sleep(Duration::from_millis(10));
    }
}

#[test]
fn tcp_notifications_default_excludes_keylogging_events() {
    let _lk = crate::tests::cfg_parse_guard();
    let (mut stream, mut reader, notification_tx, _wakeup_rx) = notification_test_client();
    sync_connection(&mut stream, &mut reader);
    send_key_input(&notification_tx);
    send_resolution_notifications(&notification_tx);
    notification_tx
        .send(ServerMessage::LayerChange { new: "base".into() })
        .expect("send layer change");
    notification_tx
        .send(ServerMessage::HoldActivated {
            key: "a".into(),
            reason: Some("timeout".into()),
        })
        .expect("send hold activation");
    notification_tx
        .send(ServerMessage::TapActivated {
            key: "a".into(),
            reason: Some("release-before-timeout".into()),
        })
        .expect("send tap activation");

    let mut line = String::new();
    reader.read_line(&mut line).expect("layer notification");
    assert!(
        line.contains("LayerChange"),
        "unexpected notification: {line}"
    );
    assert_no_notification(&mut reader);
}

#[test]
fn tcp_notifications_can_be_disabled() {
    let _lk = crate::tests::cfg_parse_guard();
    let (mut stream, mut reader, notification_tx, _wakeup_rx) = notification_test_client();
    set_subscriptions(&mut stream, &mut reader, vec![KEY_INPUT]);
    set_subscriptions(&mut stream, &mut reader, vec![]);
    send_key_input(&notification_tx);
    notification_tx
        .send(ServerMessage::LayerChange { new: "base".into() })
        .expect("send layer change");
    notification_tx
        .send(ServerMessage::HoldActivated {
            key: "a".into(),
            reason: Some("timeout".into()),
        })
        .expect("send hold activation");
    notification_tx
        .send(ServerMessage::TapActivated {
            key: "a".into(),
            reason: Some("release-before-timeout".into()),
        })
        .expect("send tap activation");
    send_push_msg_and_reload(&notification_tx);

    assert_no_notification(&mut reader);
}

#[test]
fn tcp_notifications_can_all_be_enabled() {
    let _lk = crate::tests::cfg_parse_guard();
    let (mut stream, mut reader, notification_tx, _wakeup_rx) = notification_test_client();
    assert!(
        hello_capabilities(&mut stream, &mut reader)
            .iter()
            .any(|cap| cap == "key-input")
    );
    assert_resolution_capabilities(&mut stream, &mut reader, true);
    set_subscriptions(
        &mut stream,
        &mut reader,
        vec![
            LAYER_CHANGE,
            HOLD_ACTIVATED,
            TAP_ACTIVATED,
            KEY_INPUT,
            CHORD_RESOLVED,
            TAP_DANCE_RESOLVED,
            MESSAGE_PUSH,
            CONFIG_FILE_RELOAD,
        ],
    );
    notification_tx
        .send(ServerMessage::LayerChange { new: "base".into() })
        .expect("send layer change");
    notification_tx
        .send(ServerMessage::HoldActivated {
            key: "a".into(),
            reason: Some("timeout".into()),
        })
        .expect("send hold activation");
    notification_tx
        .send(ServerMessage::TapActivated {
            key: "a".into(),
            reason: Some("release-before-timeout".into()),
        })
        .expect("send tap activation");
    send_key_input(&notification_tx);
    send_resolution_notifications(&notification_tx);
    send_push_msg_and_reload(&notification_tx);

    for notification in [
        "LayerChange",
        "HoldActivated",
        "TapActivated",
        KEY_INPUT,
        CHORD_RESOLVED,
        TAP_DANCE_RESOLVED,
        "MessagePush",
        "ConfigFileReload",
    ] {
        let mut line = String::new();
        reader.read_line(&mut line).expect("notification");
        if matches!(notification, HOLD_ACTIVATED | TAP_ACTIVATED) {
            let json: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert!(json[notification]["reason"].is_string());
        }
        if notification == KEY_INPUT {
            assert_eq!(
                line.trim_end(),
                r#"{"KeyInput":{"key":"a","action":"Press","t":125}}"#
            );
        }
        assert!(
            line.contains(notification),
            "expected {notification}, got {line}"
        );
    }
}

#[test]
fn tcp_notifications_denied_with_keylogging_disabled() {
    let _lk = crate::tests::cfg_parse_guard();
    let (mut stream, mut reader, _notification_tx, _wakeup_rx) = notification_test_client_with_cfg(
        "(defsrc a)
          (deflayer base a)",
    );
    assert!(
        !hello_capabilities(&mut stream, &mut reader)
            .iter()
            .any(|cap| cap == "key-input")
    );
    assert_resolution_capabilities(&mut stream, &mut reader, false);
    let keylogging_opts = &[
        HOLD_ACTIVATED,
        TAP_ACTIVATED,
        KEY_INPUT,
        CHORD_RESOLVED,
        TAP_DANCE_RESOLVED,
    ];
    for opt in keylogging_opts {
        let subscribe = ClientMessage::Subscribe(vec![opt.to_string()]);
        stream
            .write_all(&serde_json::to_vec(&subscribe).expect("serialize subscribe"))
            .expect("send subscribe");
        stream.write_all(b"\n").expect("terminate subscribe");
        let mut line = String::new();
        reader.read_line(&mut line).expect("current layer response");
        assert!(
            line.contains(&format!(
                "Subscribed with options [\\\"{}\\\"] while danger-tcp-allow-keylogging is false",
                opt
            )),
            "unexpected response: {line}"
        );
        line.clear();
    }
}

#[test]
fn tcp_notifications_forward_push_msg_and_reload_by_default() {
    let _lk = crate::tests::cfg_parse_guard();
    let (mut stream, mut reader, notification_tx, _wakeup_rx) =
        notification_test_client_with_cfg("(defsrc a) (deflayer base a)");
    sync_connection(&mut stream, &mut reader);
    send_push_msg_and_reload(&notification_tx);

    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    for notification in ["MessagePush", "ConfigFileReload"] {
        let mut line = String::new();
        reader.read_line(&mut line).expect("notification");
        assert!(
            line.contains(notification),
            "expected {notification}, got {line}"
        );
    }
}

#[test]
fn tcp_notifications_push_msg_and_reload_can_be_chosen_separately() {
    let _lk = crate::tests::cfg_parse_guard();
    let (mut stream, mut reader, notification_tx, _wakeup_rx) = notification_test_client();
    set_subscriptions(&mut stream, &mut reader, vec![MESSAGE_PUSH]);
    notification_tx
        .send(ServerMessage::LayerChange { new: "base".into() })
        .expect("send layer change");
    send_push_msg_and_reload(&notification_tx);

    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    let mut line = String::new();
    reader.read_line(&mut line).expect("push notification");
    assert!(
        line.contains("MessagePush"),
        "unexpected notification: {line}"
    );
    assert_no_notification(&mut reader);
}

fn send_key_input(notification_tx: &SyncSender<ServerMessage>) {
    notification_tx
        .send(ServerMessage::KeyInput {
            key: "a".into(),
            action: LiveKeyAction::Press,
            t: 125,
        })
        .expect("send key input");
}

fn hello_capabilities(stream: &mut TcpStream, reader: &mut BufReader<TcpStream>) -> Vec<String> {
    stream.write_all(b"{\"Hello\":{}}\n").expect("send hello");
    let mut line = String::new();
    reader.read_line(&mut line).expect("hello response");
    let ServerMessage::HelloOk { capabilities, .. } = serde_json::from_str(&line).unwrap() else {
        panic!("expected HelloOk, got {line}");
    };
    capabilities
}

fn assert_resolution_capabilities(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    allowed: bool,
) {
    let capabilities = hello_capabilities(stream, reader);
    for capability in ["chord-resolved", "tap-dance-resolved"] {
        assert_eq!(capabilities.iter().any(|name| name == capability), allowed);
    }
}

fn send_resolution_notifications(notification_tx: &SyncSender<ServerMessage>) {
    notification_tx
        .send(ServerMessage::ChordResolved {
            keys: "d+s".into(),
            action: "escape".into(),
            t: 125,
        })
        .unwrap();
    notification_tx
        .send(ServerMessage::TapDanceResolved {
            key: "q".into(),
            tap_count: 2,
            action: "tab".into(),
            t: 240,
        })
        .unwrap();
}

fn send_push_msg_and_reload(notification_tx: &SyncSender<ServerMessage>) {
    notification_tx
        .send(ServerMessage::MessagePush {
            message: serde_json::json!("hello"),
        })
        .expect("send push message");
    notification_tx
        .send(ServerMessage::ConfigFileReload {
            new: "cfg.kbd".into(),
        })
        .expect("send config reload");
}

#[test]
fn reload_file_only_accepts_cfg_paths() {
    let _lk = crate::tests::cfg_parse_guard();
    let mut k =
        Kanata::new_from_str("(defsrc a)(deflayer base a)", Default::default()).expect("parse cfg");
    k.cfg_paths = vec!["./cfg_samples/minimal.kbd".into()];
    let reload_file = |path: &str| ClientMessage::ReloadFile {
        path: path.into(),
        wait: None,
        timeout_ms: None,
    };
    k.handle_client_command(reload_file("cfg_samples/minimal.kbd"))
        .expect("path passed with --cfg is accepted");
    k.handle_client_command(reload_file("cfg_samples/kanata.kbd"))
        .expect_err("path not passed with --cfg is refused");
}
