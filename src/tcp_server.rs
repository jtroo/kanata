use crate::Kanata;
use crate::oskbd::*;

#[cfg(feature = "tcp_server")]
use kanata_tcp_protocol::*;
use parking_lot::Mutex;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::SyncSender as Sender;

#[cfg(feature = "tcp_server")]
type HashMap<K, V> = rustc_hash::FxHashMap<K, V>;
#[cfg(feature = "tcp_server")]
use kanata_parser::cfg::SimpleSExpr;
#[cfg(feature = "tcp_server")]
use std::io::Write;
#[cfg(feature = "tcp_server")]
use std::net::{TcpListener, TcpStream};

#[cfg(feature = "tcp_server")]
const LAYER_CHANGE_SUBSCRIPTION: u8 = 1 << 0;
#[cfg(feature = "tcp_server")]
const HOLD_ACTIVATED_SUBSCRIPTION: u8 = 1 << 1;
#[cfg(feature = "tcp_server")]
const TAP_ACTIVATED_SUBSCRIPTION: u8 = 1 << 2;
#[cfg(feature = "tcp_server")]
const MESSAGE_PUSH_SUBSCRIPTION: u8 = 1 << 3;
#[cfg(feature = "tcp_server")]
const CONFIG_FILE_RELOAD_SUBSCRIPTION: u8 = 1 << 4;
#[cfg(feature = "tcp_server")]
const KEY_INPUT_SUBSCRIPTION: u8 = 1 << 5;
#[cfg(feature = "tcp_server")]
const CHORD_RESOLVED_SUBSCRIPTION: u8 = 1 << 6;
#[cfg(feature = "tcp_server")]
const TAP_DANCE_RESOLVED_SUBSCRIPTION: u8 = 1 << 7;
#[cfg(feature = "tcp_server")]
const DEFAULT_SUBSCRIPTIONS: u8 =
    LAYER_CHANGE_SUBSCRIPTION | MESSAGE_PUSH_SUBSCRIPTION | CONFIG_FILE_RELOAD_SUBSCRIPTION;

#[cfg(feature = "tcp_server")]
pub struct Connection {
    pub stream: TcpStream,
    subscriptions: u8,
}

#[cfg(feature = "tcp_server")]
impl Connection {
    fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            subscriptions: DEFAULT_SUBSCRIPTIONS,
        }
    }

    fn set_subscriptions(&mut self, options: &[String]) -> Result<(), String> {
        let mut subscriptions = 0;
        for option in options {
            subscriptions |= match option.as_str() {
                LAYER_CHANGE => LAYER_CHANGE_SUBSCRIPTION,
                HOLD_ACTIVATED => HOLD_ACTIVATED_SUBSCRIPTION,
                TAP_ACTIVATED => TAP_ACTIVATED_SUBSCRIPTION,
                KEY_INPUT => KEY_INPUT_SUBSCRIPTION,
                CHORD_RESOLVED => CHORD_RESOLVED_SUBSCRIPTION,
                TAP_DANCE_RESOLVED => TAP_DANCE_RESOLVED_SUBSCRIPTION,
                MESSAGE_PUSH => MESSAGE_PUSH_SUBSCRIPTION,
                CONFIG_FILE_RELOAD => CONFIG_FILE_RELOAD_SUBSCRIPTION,
                _ => {
                    return Err(format!(
                        "unknown subscription option {option:?}; valid options: {}",
                        VALID_SUBSCRIBE_OPTIONS.join(", ")
                    ));
                }
            };
        }
        self.subscriptions = subscriptions;
        Ok(())
    }

    pub fn is_subscribed_to(&self, message: &ServerMessage) -> bool {
        let subscription = match message {
            ServerMessage::LayerChange { .. } => LAYER_CHANGE_SUBSCRIPTION,
            ServerMessage::HoldActivated { .. } => HOLD_ACTIVATED_SUBSCRIPTION,
            ServerMessage::TapActivated { .. } => TAP_ACTIVATED_SUBSCRIPTION,
            ServerMessage::KeyInput { .. } => KEY_INPUT_SUBSCRIPTION,
            ServerMessage::ChordResolved { .. } => CHORD_RESOLVED_SUBSCRIPTION,
            ServerMessage::TapDanceResolved { .. } => TAP_DANCE_RESOLVED_SUBSCRIPTION,
            ServerMessage::MessagePush { .. } => MESSAGE_PUSH_SUBSCRIPTION,
            ServerMessage::ConfigFileReload { .. } => CONFIG_FILE_RELOAD_SUBSCRIPTION,
            _ => return false,
        };
        self.subscriptions & subscription != 0
    }
}

#[cfg(feature = "tcp_server")]
pub type Connections = Arc<Mutex<HashMap<String, Connection>>>;

#[cfg(not(feature = "tcp_server"))]
pub type Connections = ();

#[cfg(feature = "tcp_server")]
use kanata_parser::custom_action::FakeKeyAction;

#[cfg(feature = "tcp_server")]
fn send_response(
    stream: &mut TcpStream,
    response: ServerResponse,
    connections: &Connections,
    addr: &str,
) -> bool {
    if let Err(write_err) = stream.write_all(&response.as_bytes()) {
        log::error!("stream write error: {write_err}");
        connections.lock().remove(addr);
        return false;
    }
    true
}

#[cfg(feature = "tcp_server")]
fn to_action(val: FakeKeyActionMessage) -> FakeKeyAction {
    match val {
        FakeKeyActionMessage::Press => FakeKeyAction::Press,
        FakeKeyActionMessage::Release => FakeKeyAction::Release,
        FakeKeyActionMessage::Tap => FakeKeyAction::Tap,
        FakeKeyActionMessage::Toggle => FakeKeyAction::Toggle,
    }
}

/// Handles reload commands with optional wait/timeout for completion confirmation.
/// Returns false if the connection should be closed, true otherwise.
#[cfg(feature = "tcp_server")]
#[allow(clippy::too_many_arguments)]
fn handle_reload_with_wait(
    reload_cmd: ClientMessage,
    wait: Option<bool>,
    timeout_ms: Option<u64>,
    stream: &mut TcpStream,
    kanata: &Arc<Mutex<Kanata>>,
    connections: &Connections,
    addr: &str,
    wakeup_channel: &Sender<KeyEvent>,
) -> bool {
    let (response, reload_ok) = match kanata.lock().handle_client_command(reload_cmd) {
        Ok(_) => (ServerResponse::Ok, true),
        Err(e) => (
            ServerResponse::Error {
                msg: format!("{e}"),
            },
            false,
        ),
    };
    if !send_response(stream, response, connections, addr) {
        return false;
    }

    // If wait flag is set and reload succeeded, poll for completion
    if reload_ok && wait.unwrap_or(false) {
        // The processing loop may be blocked waiting for input and only does
        // the reload once woken up, so wake it now instead of after the wait.
        use kanata_parser::keys::*;
        wakeup_channel
            .send(KeyEvent::new(OsCode::KEY_RESERVED, KeyValue::WakeUp))
            .expect("write key event");
        let timeout_ms = timeout_ms.unwrap_or(5000);
        let start = std::time::Instant::now();
        let timeout_duration = std::time::Duration::from_millis(timeout_ms);

        while start.elapsed() < timeout_duration {
            if kanata.lock().is_reload_complete() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let timed_out = start.elapsed() >= timeout_duration;

        let ok = kanata.lock().last_reload_succeeded();
        let msg = ServerMessage::ReloadResult {
            ok,
            timeout_ms: if timed_out { Some(timeout_ms) } else { None },
        };
        if let Err(err) = stream.write_all(&msg.as_bytes()) {
            log::error!("Error writing ReloadResult: {err}");
            connections.lock().remove(addr);
            return false;
        }
        let _ = stream.flush();
    }
    true
}

#[cfg(feature = "tcp_server")]
pub struct TcpServer {
    pub address: SocketAddr,
    pub connections: Connections,
    pub wakeup_channel: Sender<KeyEvent>,
}

#[cfg(not(feature = "tcp_server"))]
pub struct TcpServer {
    pub connections: Connections,
}

impl TcpServer {
    #[cfg(feature = "tcp_server")]
    pub fn new(address: SocketAddr, wakeup_channel: Sender<KeyEvent>) -> Self {
        Self {
            address,
            connections: Arc::new(Mutex::new(HashMap::default())),
            wakeup_channel,
        }
    }

    #[cfg(not(feature = "tcp_server"))]
    pub fn new(_address: SocketAddr, _wakeup_channel: Sender<KeyEvent>) -> Self {
        Self { connections: () }
    }

    #[cfg(feature = "tcp_server")]
    pub fn start(&mut self, kanata: Arc<Mutex<Kanata>>) {
        use kanata_parser::cfg::FAKE_KEY_ROW;

        use crate::kanata::handle_fakekey_action;

        let listener = TcpListener::bind(self.address).expect("TCP server starts");

        let connections = self.connections.clone();
        let wakeup_channel = self.wakeup_channel.clone();

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(mut stream) => {
                        {
                            let k = kanata.lock();
                            log::info!(
                                "new client connection, sending initial LayerChange event to inform them of current layer"
                            );
                            if let Err(e) = stream.write(
                                &ServerMessage::LayerChange {
                                    new: k.layer_info[k.layout.b().current_layer()].name.clone(),
                                }
                                .as_bytes(),
                            ) {
                                log::warn!("failed to write to stream, dropping it: {e:?}");
                                continue;
                            }
                        }

                        let addr = match stream.peer_addr() {
                            Ok(addr) => addr.to_string(),
                            Err(e) => {
                                log::warn!("failed to get peer address, using fallback: {e:?}");
                                format!("unknown_{}", std::ptr::addr_of!(stream) as usize)
                            }
                        };

                        // Cloning needs a new file descriptor, so it fails when the process is
                        // out of them. Drop this client instead of panicking the accept thread.
                        let (writer_stream, reader_stream) =
                            match (stream.try_clone(), stream.try_clone()) {
                                (Ok(writer_stream), Ok(reader_stream)) => {
                                    (writer_stream, reader_stream)
                                }
                                (Err(e), _) | (_, Err(e)) => {
                                    log::error!(
                                        "failed to clone stream, dropping client {addr}: {e:?}"
                                    );
                                    continue;
                                }
                            };
                        connections
                            .lock()
                            .insert(addr.clone(), Connection::new(writer_stream));
                        let reader = serde_json::Deserializer::from_reader(reader_stream)
                            .into_iter::<ClientMessage>();

                        log::info!("listening for incoming messages {addr}");

                        let connections = connections.clone();
                        let kanata = kanata.clone();
                        let wakeup_channel = wakeup_channel.clone();
                        std::thread::spawn(move || {
                            for v in reader {
                                match v {
                                    Ok(event) => {
                                        log::debug!("tcp server received command: {:?}", event);
                                        match event {
                                            ClientMessage::Subscribe(options) => {
                                                let allow_keylogging =
                                                    kanata.lock().allows_keylogging();
                                                let result = connections
                                                    .lock()
                                                    .get_mut(&addr)
                                                    .ok_or_else(|| {
                                                        "connection was removed".to_string()
                                                    })
                                                    .and_then(|connection| {
                                                        if !allow_keylogging && options.iter().any(|s| kanata_tcp_protocol::subscribe_option_is_keylogging(s)) {
                                                            return Err(format!("Subscribed with options {:?} while danger-tcp-allow-keylogging is false.\n\
                                                                               The kanata config must set the option to true to allow this subscribe command.", options));
                                                        }
                                                        connection.set_subscriptions(&options)
                                                    });
                                                if let Err(msg) = result
                                                    && !send_response(
                                                        &mut stream,
                                                        ServerResponse::Error { msg },
                                                        &connections,
                                                        &addr,
                                                    )
                                                {
                                                    break;
                                                }
                                            }
                                            ClientMessage::ChangeLayer { new } => {
                                                kanata.lock().change_layer(new);
                                            }
                                            ClientMessage::RequestLayerNames {} => {
                                                let msg = ServerMessage::LayerNames {
                                                    names: kanata
                                                        .lock()
                                                        .layer_info
                                                        .iter()
                                                        .map(|info| info.name.clone())
                                                        .collect::<Vec<_>>(),
                                                };
                                                match stream.write_all(&msg.as_bytes()) {
                                                    Ok(_) => {}
                                                    Err(err) => log::error!(
                                                        "server could not send response: {err}"
                                                    ),
                                                }
                                            }
                                            ClientMessage::RequestFakeKeyNames {} => {
                                                let msg = ServerMessage::FakeKeyNames {
                                                    names: kanata
                                                        .lock()
                                                        .virtual_keys
                                                        .keys()
                                                        .cloned()
                                                        .collect::<Vec<_>>(),
                                                };
                                                match stream.write_all(&msg.as_bytes()) {
                                                    Ok(_) => {}
                                                    Err(err) => log::error!(
                                                        "server could not send response: {err}"
                                                    ),
                                                }
                                            }
                                            ClientMessage::ActOnFakeKey { name, action } => {
                                                let mut k = kanata.lock();
                                                let index = match k.virtual_keys.get(&name) {
                                                    Some(index) => Some(*index as u16),
                                                    None => {
                                                        if let Err(e) = stream.write_all(
                                                            &ServerMessage::Error {
                                                                msg: format!(
                                                                    "unknown virtual/fake key: {name}"
                                                                ),
                                                            }
                                                            .as_bytes(),
                                                        ) {
                                                            log::error!("stream write error: {e}");
                                                            connections.lock().remove(&addr);
                                                            break;
                                                        }
                                                        continue;
                                                    }
                                                };
                                                if let Some(index) = index {
                                                    log::info!(
                                                        "tcp server fake-key action: {name},{action:?}"
                                                    );
                                                    handle_fakekey_action(
                                                        to_action(action),
                                                        k.layout.bm(),
                                                        FAKE_KEY_ROW,
                                                        index,
                                                    );
                                                }
                                                drop(k);
                                            }
                                            ClientMessage::SetMouse { x, y } => {
                                                log::info!(
                                                    "tcp server SetMouse action: x {x} y {y}"
                                                );
                                                match kanata.lock().kbd_out.set_mouse(x, y) {
                                                    Ok(_) => {
                                                        log::info!(
                                                            "sucessfully did set mouse position to: x {x} y {y}"
                                                        );
                                                    }
                                                    Err(e) => {
                                                        log::error!(
                                                            "Failed to set mouse position: {}",
                                                            e
                                                        );
                                                    }
                                                }
                                            }
                                            ClientMessage::RequestCurrentLayerInfo {} => {
                                                let mut k = kanata.lock();
                                                let cur_layer = k.layout.bm().current_layer();
                                                let msg = ServerMessage::CurrentLayerInfo {
                                                    name: k.layer_info[cur_layer].name.clone(),
                                                    cfg_text: k.layer_info[cur_layer]
                                                        .cfg_text
                                                        .clone(),
                                                };
                                                drop(k);
                                                match stream.write_all(&msg.as_bytes()) {
                                                    Ok(_) => {}
                                                    Err(err) => log::error!(
                                                        "Error writing response to RequestCurrentLayerInfo: {err}"
                                                    ),
                                                }
                                            }
                                            ClientMessage::RequestCurrentLayerName {} => {
                                                let mut k = kanata.lock();
                                                let cur_layer = k.layout.bm().current_layer();
                                                let msg = ServerMessage::CurrentLayerName {
                                                    name: k.layer_info[cur_layer].name.clone(),
                                                };
                                                drop(k);
                                                match stream.write_all(&msg.as_bytes()) {
                                                    Ok(_) => {}
                                                    Err(err) => log::error!(
                                                        "Error writing response to RequestCurrentLayerName: {err}"
                                                    ),
                                                }
                                            }
                                            // New command: Hello - capability detection
                                            ClientMessage::Hello {} => {
                                                let version = env!("CARGO_PKG_VERSION").to_string();
                                                let mut capabilities = vec![
                                                    "reload".to_string(),
                                                    "layer-names".to_string(),
                                                    "fake-key-names".to_string(),
                                                    "layer-change".to_string(),
                                                    "hold-activated".to_string(),
                                                    "tap-activated".to_string(),
                                                    "current-layer-name".to_string(),
                                                    "current-layer-info".to_string(),
                                                    "fake-key".to_string(),
                                                    "set-mouse".to_string(),
                                                    "subscribe".to_string(),
                                                ];
                                                if kanata.lock().allows_keylogging() {
                                                    capabilities.extend([
                                                        "key-input".to_string(),
                                                        "chord-resolved".to_string(),
                                                        "tap-dance-resolved".to_string(),
                                                    ]);
                                                }
                                                let msg = ServerMessage::HelloOk {
                                                    version,
                                                    protocol: 1,
                                                    capabilities,
                                                };
                                                match stream.write_all(&msg.as_bytes()) {
                                                    Ok(_) => {
                                                        let _ = stream.flush();
                                                    }
                                                    Err(err) => {
                                                        log::error!(
                                                            "Error writing HelloOk response: {err}"
                                                        );
                                                        connections.lock().remove(&addr);
                                                        break;
                                                    }
                                                }
                                            }
                                            // Reload commands with optional wait/timeout
                                            ClientMessage::Reload { wait, timeout_ms } => {
                                                log::info!("tcp server Reload action");
                                                if !handle_reload_with_wait(
                                                    ClientMessage::Reload { wait, timeout_ms },
                                                    wait,
                                                    timeout_ms,
                                                    &mut stream,
                                                    &kanata,
                                                    &connections,
                                                    &addr,
                                                    &wakeup_channel,
                                                ) {
                                                    break;
                                                }
                                            }
                                            ClientMessage::ReloadNext { wait, timeout_ms } => {
                                                log::info!("tcp server ReloadNext action");
                                                if !handle_reload_with_wait(
                                                    ClientMessage::ReloadNext { wait, timeout_ms },
                                                    wait,
                                                    timeout_ms,
                                                    &mut stream,
                                                    &kanata,
                                                    &connections,
                                                    &addr,
                                                    &wakeup_channel,
                                                ) {
                                                    break;
                                                }
                                            }
                                            ClientMessage::ReloadPrev { wait, timeout_ms } => {
                                                log::info!("tcp server ReloadPrev action");
                                                if !handle_reload_with_wait(
                                                    ClientMessage::ReloadPrev { wait, timeout_ms },
                                                    wait,
                                                    timeout_ms,
                                                    &mut stream,
                                                    &kanata,
                                                    &connections,
                                                    &addr,
                                                    &wakeup_channel,
                                                ) {
                                                    break;
                                                }
                                            }
                                            ClientMessage::ReloadNum {
                                                index,
                                                wait,
                                                timeout_ms,
                                            } => {
                                                log::info!(
                                                    "tcp server ReloadNum action: index {index}"
                                                );
                                                if !handle_reload_with_wait(
                                                    ClientMessage::ReloadNum {
                                                        index,
                                                        wait,
                                                        timeout_ms,
                                                    },
                                                    wait,
                                                    timeout_ms,
                                                    &mut stream,
                                                    &kanata,
                                                    &connections,
                                                    &addr,
                                                    &wakeup_channel,
                                                ) {
                                                    break;
                                                }
                                            }
                                            ClientMessage::ReloadFile {
                                                path,
                                                wait,
                                                timeout_ms,
                                            } => {
                                                log::info!(
                                                    "tcp server ReloadFile action: path {path}"
                                                );
                                                if !handle_reload_with_wait(
                                                    ClientMessage::ReloadFile {
                                                        path,
                                                        wait,
                                                        timeout_ms,
                                                    },
                                                    wait,
                                                    timeout_ms,
                                                    &mut stream,
                                                    &kanata,
                                                    &connections,
                                                    &addr,
                                                    &wakeup_channel,
                                                ) {
                                                    break;
                                                }
                                            }
                                        }
                                        use kanata_parser::keys::*;
                                        wakeup_channel
                                            .send(KeyEvent::new(
                                                OsCode::KEY_RESERVED,
                                                KeyValue::WakeUp,
                                            ))
                                            .expect("write key event");
                                    }
                                    Err(e) => {
                                        log::warn!(
                                            "client sent an invalid message, disconnecting them. Err: {e:?}"
                                        );
                                        // Send proper error response for malformed JSON
                                        let response = ServerResponse::Error {
                                            msg: format!("Failed to deserialize command: {e}"),
                                        };
                                        let _ = stream.write_all(&response.as_bytes());
                                        connections.lock().remove(&addr);
                                        break;
                                    }
                                }
                            }
                            // The reader also ends when the client disconnects. Without this, the
                            // notification stream stays in the map, holding a file descriptor,
                            // until a later broadcast to it fails.
                            connections.lock().remove(&addr);
                        });
                    }
                    Err(_) => log::error!("not able to accept client connection"),
                }
            }
        });
    }

    #[cfg(not(feature = "tcp_server"))]
    pub fn start(&mut self, _kanata: Arc<Mutex<Kanata>>) {}
}

#[cfg(feature = "tcp_server")]
pub fn simple_sexpr_to_json_array(exprs: &[SimpleSExpr]) -> serde_json::Value {
    let mut result = Vec::new();

    for expr in exprs.iter() {
        match expr {
            SimpleSExpr::Atom(s) => result.push(serde_json::Value::String(s.clone())),
            SimpleSExpr::List(list) => result.push(simple_sexpr_to_json_array(list)),
        }
    }

    serde_json::Value::Array(result)
}
