use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use aardvark_ftp_plugin::{CAPABILITIES, PLUGIN_ID, aardvark_plugin_entry_v0};
use aardvark_plugin_api::{
    ApiHeader, ByteSpan, CancelOperationFn, HostApi, OperationCallbacks, OperationHandle,
    OperationKind, OperationRequest, Progress, Status, capability,
};
use aardvark_plugin_host::{LoadedPlugin, discover, platform_library_name};
use aardvark_plugin_sdk::{
    contract_test::{decode_fields, decode_result, encode_fields, encode_request},
    typed::{
        Credential, DataMode, DeleteKind, LocationConnection, LocationRequest, LocationResult,
        OperationResult, Request as TypedRequest, Security,
    },
};
use libunftp::ServerBuilder;
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use suppaftp::rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use tempfile::TempDir;
use tokio::runtime::Runtime;
use unftp_sbe_fs::Filesystem;

#[allow(unsafe_code)]
unsafe extern "C" fn complete(
    context: *mut core::ffi::c_void,
    _handle: OperationHandle,
    status: Status,
    payload: ByteSpan,
    error: ByteSpan,
) {
    let sender = unsafe { &*context.cast::<mpsc::Sender<(Status, Vec<u8>, Vec<u8>)>>() };
    let copy = |span: ByteSpan| {
        if span.len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(span.ptr, span.len) }.to_vec()
        }
    };
    sender.send((status, copy(payload), copy(error))).unwrap();
}

#[allow(unsafe_code)]
fn invoke(kind: OperationKind, fields: &[&[u8]]) -> (Status, Vec<u8>, Vec<u8>) {
    let payload = encode_fields(fields).unwrap();
    invoke_request(kind, 0, &payload)
}

#[allow(unsafe_code)]
fn invoke_request(
    kind: OperationKind,
    payload_version: u32,
    payload: &[u8],
) -> (Status, Vec<u8>, Vec<u8>) {
    let request = OperationRequest {
        header: ApiHeader::for_type::<OperationRequest>(),
        kind,
        payload_version,
        payload: ByteSpan::from_slice(payload),
    };
    let (sender, receiver) = mpsc::channel();
    let sender = Box::new(sender);
    let callbacks = OperationCallbacks {
        header: ApiHeader::for_type::<OperationCallbacks>(),
        context: (&*sender as *const _ as *mut _),
        progress: None,
        complete: Some(complete),
    };
    let host = HostApi {
        header: ApiHeader::for_type::<HostApi>(),
        _reserved: 0,
    };
    let api = unsafe { aardvark_plugin_entry_v0(&host) };
    let mut handle = 0;
    let started = unsafe {
        ((*api).start_operation.unwrap())((*api).plugin_context, &request, &callbacks, &mut handle)
    };
    assert_eq!(started, Status::OK);
    receiver.recv_timeout(Duration::from_secs(5)).unwrap()
}

fn invoke_typed_location(request: LocationRequest) -> (Status, Option<LocationResult>, Vec<u8>) {
    let typed = TypedRequest::Location(request);
    let raw = encode_request(&typed).unwrap();
    let (status, payload, error) = invoke_request(raw.kind, raw.payload_version, &raw.payload);
    let result = (status == Status::OK).then(|| {
        let OperationResult::Location(result) = decode_result(&typed, payload).unwrap() else {
            unreachable!("Location request produced a non-Location result")
        };
        result
    });
    (status, result, error)
}

fn typed_connection(address: SocketAddr) -> LocationConnection {
    typed_connection_with(address, DataMode::Passive, "ignored")
}

fn typed_connection_with(
    address: SocketAddr,
    mode: DataMode,
    password: &str,
) -> LocationConnection {
    LocationConnection {
        host: address.ip().to_string(),
        port: address.port(),
        security: Security::Plain,
        mode,
        username: Credential::from("user"),
        password: Credential::from(password),
        additional_trust_root: Vec::new(),
    }
}

struct CancellingContext {
    sender: mpsc::Sender<(Status, Vec<u8>, Vec<u8>)>,
    plugin_context: *mut core::ffi::c_void,
    cancel: CancelOperationFn,
}

#[allow(unsafe_code)]
unsafe extern "C" fn cancelling_progress(
    context: *mut core::ffi::c_void,
    handle: OperationHandle,
    _progress: Progress,
) {
    let context = unsafe { &*context.cast::<CancellingContext>() };
    let status = unsafe { (context.cancel)(context.plugin_context, handle) };
    assert_eq!(status, Status::OK);
}

#[allow(unsafe_code)]
unsafe extern "C" fn cancelling_complete(
    context: *mut core::ffi::c_void,
    _handle: OperationHandle,
    status: Status,
    payload: ByteSpan,
    error: ByteSpan,
) {
    let context = unsafe { &*context.cast::<CancellingContext>() };
    let copy = |span: ByteSpan| {
        if span.len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(span.ptr, span.len) }.to_vec()
        }
    };
    context
        .sender
        .send((status, copy(payload), copy(error)))
        .unwrap();
}

fn invoke_cancel_typed_location_on_progress(
    request: LocationRequest,
) -> (Status, Vec<u8>, Vec<u8>) {
    let raw = encode_request(&TypedRequest::Location(request)).unwrap();
    invoke_cancel_on_progress_request(raw.kind, raw.payload_version, &raw.payload)
}

#[allow(unsafe_code)]
fn invoke_cancel_on_progress_request(
    kind: OperationKind,
    payload_version: u32,
    payload: &[u8],
) -> (Status, Vec<u8>, Vec<u8>) {
    let request = OperationRequest {
        header: ApiHeader::for_type::<OperationRequest>(),
        kind,
        payload_version,
        payload: ByteSpan::from_slice(payload),
    };
    let host = HostApi {
        header: ApiHeader::for_type::<HostApi>(),
        _reserved: 0,
    };
    let api = unsafe { aardvark_plugin_entry_v0(&host) };
    let (sender, receiver) = mpsc::channel();
    let context = Box::new(CancellingContext {
        sender,
        plugin_context: unsafe { (*api).plugin_context },
        cancel: unsafe { (*api).cancel_operation.unwrap() },
    });
    let callbacks = OperationCallbacks {
        header: ApiHeader::for_type::<OperationCallbacks>(),
        context: (&*context as *const _ as *mut _),
        progress: Some(cancelling_progress),
        complete: Some(cancelling_complete),
    };
    let mut handle = 0;
    let started = unsafe {
        ((*api).start_operation.unwrap())((*api).plugin_context, &request, &callbacks, &mut handle)
    };
    assert_eq!(started, Status::OK);
    receiver.recv_timeout(Duration::from_secs(5)).unwrap()
}

#[allow(unsafe_code)]
fn invoke_cancel_after(
    kind: OperationKind,
    fields: &[&[u8]],
    delay: Duration,
) -> (Status, Vec<u8>, Vec<u8>) {
    let payload = encode_fields(fields).unwrap();
    let request = OperationRequest {
        header: ApiHeader::for_type::<OperationRequest>(),
        kind,
        payload_version: 0,
        payload: ByteSpan::from_slice(&payload),
    };
    let host = HostApi {
        header: ApiHeader::for_type::<HostApi>(),
        _reserved: 0,
    };
    let api = unsafe { aardvark_plugin_entry_v0(&host) };
    let (sender, receiver) = mpsc::channel();
    let sender = Box::new(sender);
    let callbacks = OperationCallbacks {
        header: ApiHeader::for_type::<OperationCallbacks>(),
        context: (&*sender as *const _ as *mut _),
        progress: None,
        complete: Some(complete),
    };
    let mut handle = 0;
    let started = unsafe {
        ((*api).start_operation.unwrap())((*api).plugin_context, &request, &callbacks, &mut handle)
    };
    assert_eq!(started, Status::OK);
    thread::sleep(delay);
    assert_eq!(
        unsafe { ((*api).cancel_operation.unwrap())((*api).plugin_context, handle) },
        Status::OK
    );
    receiver.recv_timeout(Duration::from_secs(3)).unwrap()
}

#[derive(Clone, Copy)]
enum Mode {
    Passive,
    Active,
}

fn scripted_server(mode: Mode, accept_password: bool) -> (SocketAddr, thread::JoinHandle<()>) {
    scripted_server_with_store(mode, accept_password, Arc::default())
}

fn scripted_server_with_store(
    mode: Mode,
    accept_password: bool,
    store: Arc<Mutex<HashMap<String, Vec<u8>>>>,
) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let thread = thread::spawn(move || {
        let (mut control, _) = listener.accept().unwrap();
        control.write_all(b"220 scripted FTP ready\r\n").unwrap();
        let mut reader = BufReader::new(control.try_clone().unwrap());
        let mut passive = None;
        let mut active = None;
        let mut rename_from = None;
        loop {
            let mut command = String::new();
            if reader.read_line(&mut command).unwrap() == 0 {
                break;
            }
            let command = command.trim_end();
            if command.starts_with("USER ") {
                control.write_all(b"331 password required\r\n").unwrap();
            } else if command.starts_with("PASS ") {
                if accept_password {
                    control.write_all(b"230 logged in\r\n").unwrap();
                } else {
                    control.write_all(b"530 login incorrect\r\n").unwrap();
                    break;
                }
            } else if command == "EPSV" && matches!(mode, Mode::Passive) {
                let data = TcpListener::bind("127.0.0.1:0").unwrap();
                let port = data.local_addr().unwrap().port();
                passive = Some(data);
                writeln!(control, "229 Entering Extended Passive Mode (|||{port}|)\r").unwrap();
            } else if let Some(value) = command.strip_prefix("PORT ") {
                let values: Vec<u16> = value.split(',').map(|part| part.parse().unwrap()).collect();
                active = Some(SocketAddr::from((
                    [
                        values[0] as u8,
                        values[1] as u8,
                        values[2] as u8,
                        values[3] as u8,
                    ],
                    values[4] * 256 + values[5],
                )));
                control.write_all(b"200 PORT accepted\r\n").unwrap();
            } else if command.starts_with("LIST") {
                let mut data = match mode {
                    Mode::Passive => passive.take().unwrap().accept().unwrap().0,
                    Mode::Active => TcpStream::connect(active.take().unwrap()).unwrap(),
                };
                control.write_all(b"150 opening data\r\n").unwrap();
                data.write_all(b"-rw-r--r-- 1 ftp ftp 5 Jul 29 2026 hello.txt\r\n")
                    .unwrap();
                drop(data);
                control.write_all(b"226 transfer complete\r\n").unwrap();
            } else if let Some(path) = command.strip_prefix("SIZE ") {
                let size = store.lock().unwrap().get(path).map(Vec::len).unwrap_or(0);
                writeln!(control, "213 {size}\r").unwrap();
            } else if let Some(path) = command.strip_prefix("STOR ") {
                let mut data = match mode {
                    Mode::Passive => passive.take().unwrap().accept().unwrap().0,
                    Mode::Active => TcpStream::connect(active.take().unwrap()).unwrap(),
                };
                control.write_all(b"150 opening data\r\n").unwrap();
                let mut bytes = Vec::new();
                data.read_to_end(&mut bytes).unwrap();
                store.lock().unwrap().insert(path.to_owned(), bytes);
                control.write_all(b"226 transfer complete\r\n").unwrap();
            } else if let Some(path) = command.strip_prefix("RETR ") {
                let mut data = match mode {
                    Mode::Passive => passive.take().unwrap().accept().unwrap().0,
                    Mode::Active => TcpStream::connect(active.take().unwrap()).unwrap(),
                };
                control.write_all(b"150 opening data\r\n").unwrap();
                let bytes = store.lock().unwrap().get(path).cloned().unwrap_or_default();
                data.write_all(&bytes).unwrap();
                drop(data);
                control.write_all(b"226 transfer complete\r\n").unwrap();
            } else if let Some(path) = command.strip_prefix("RNFR ") {
                rename_from = Some(path.to_owned());
                control.write_all(b"350 rename pending\r\n").unwrap();
            } else if let Some(path) = command.strip_prefix("RNTO ") {
                let source = rename_from.take().unwrap();
                let bytes = store.lock().unwrap().remove(&source).unwrap();
                store.lock().unwrap().insert(path.to_owned(), bytes);
                control.write_all(b"250 renamed\r\n").unwrap();
            } else if let Some(path) = command.strip_prefix("DELE ") {
                store.lock().unwrap().remove(path);
                control.write_all(b"250 deleted\r\n").unwrap();
            } else if command == "QUIT" {
                control.write_all(b"221 bye\r\n").unwrap();
                break;
            } else {
                control.write_all(b"500 unsupported\r\n").unwrap();
            }
        }
    });
    (address, thread)
}

struct PublicationRaceServer {
    address: SocketAddr,
    store: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    thread: thread::JoinHandle<()>,
}

#[derive(Clone, Copy)]
enum CleanupBehavior {
    Delete,
    RejectDelete,
    DropConnection,
}

fn publication_race_server(
    overwrites_on_rename: bool,
    cleanup_behavior: CleanupBehavior,
) -> PublicationRaceServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let store = Arc::new(Mutex::new(HashMap::new()));
    let server_store = Arc::clone(&store);
    let server = thread::spawn(move || {
        let connection_count = if overwrites_on_rename { 1 } else { 2 };
        for connection_index in 0..connection_count {
            let (mut control, _) = listener.accept().unwrap();
            if connection_index == 1 && matches!(cleanup_behavior, CleanupBehavior::DropConnection)
            {
                continue;
            }
            control.write_all(b"220 publication race FTP\r\n").unwrap();
            let mut reader = BufReader::new(control.try_clone().unwrap());
            let mut passive = None;
            let mut rename_from = None;
            loop {
                let mut command = String::new();
                if reader.read_line(&mut command).unwrap() == 0 {
                    break;
                }
                let command = command.trim_end();
                if command.starts_with("USER ") {
                    control.write_all(b"331 password required\r\n").unwrap();
                } else if command.starts_with("PASS ") {
                    control.write_all(b"230 logged in\r\n").unwrap();
                } else if command == "EPSV" {
                    let data = TcpListener::bind("127.0.0.1:0").unwrap();
                    let port = data.local_addr().unwrap().port();
                    passive = Some(data);
                    writeln!(control, "229 Entering Extended Passive Mode (|||{port}|)\r").unwrap();
                } else if let Some(path) = command.strip_prefix("STOR ") {
                    let mut data = passive.take().unwrap().accept().unwrap().0;
                    control.write_all(b"150 opening data\r\n").unwrap();
                    let mut bytes = Vec::new();
                    data.read_to_end(&mut bytes).unwrap();
                    server_store.lock().unwrap().insert(path.to_owned(), bytes);
                    control.write_all(b"226 transfer complete\r\n").unwrap();
                } else if let Some(path) = command.strip_prefix("RNFR ") {
                    rename_from = Some(path.to_owned());
                    control.write_all(b"350 rename pending\r\n").unwrap();
                } else if let Some(path) = command.strip_prefix("RNTO ") {
                    let source = rename_from.take().unwrap();
                    let mut store = server_store.lock().unwrap();
                    // This is the race AAR-35 is about: another client publishes
                    // after the last observation but immediately before RNTO.
                    store.insert(path.to_owned(), b"late destination".to_vec());
                    if overwrites_on_rename {
                        let bytes = store.remove(&source).unwrap();
                        store.insert(path.to_owned(), bytes);
                        control.write_all(b"250 renamed\r\n").unwrap();
                    } else {
                        control
                            .write_all(b"553 destination already exists\r\n")
                            .unwrap();
                    }
                } else if let Some(path) = command.strip_prefix("DELE ") {
                    if matches!(cleanup_behavior, CleanupBehavior::RejectDelete) {
                        control.write_all(b"550 delete rejected\r\n").unwrap();
                    } else {
                        server_store.lock().unwrap().remove(path);
                        control.write_all(b"250 deleted\r\n").unwrap();
                    }
                } else if command == "QUIT" {
                    control.write_all(b"221 bye\r\n").unwrap();
                    break;
                } else {
                    control.write_all(b"500 unsupported\r\n").unwrap();
                }
            }
        }
    });
    PublicationRaceServer {
        address,
        store,
        thread: server,
    }
}

fn interrupted_download_server() -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let thread = thread::spawn(move || {
        for complete in [false, true] {
            let (mut control, _) = listener.accept().unwrap();
            control.write_all(b"220 reconnect fixture\r\n").unwrap();
            let mut reader = BufReader::new(control.try_clone().unwrap());
            let mut passive = None;
            loop {
                let mut command = String::new();
                if reader.read_line(&mut command).unwrap() == 0 {
                    break;
                }
                let command = command.trim_end();
                if command.starts_with("USER ") {
                    control.write_all(b"331 password\r\n").unwrap();
                } else if command.starts_with("PASS ") {
                    control.write_all(b"230 logged in\r\n").unwrap();
                } else if command.starts_with("SIZE ") {
                    control.write_all(b"213 10\r\n").unwrap();
                } else if command == "EPSV" {
                    let data = TcpListener::bind("127.0.0.1:0").unwrap();
                    let port = data.local_addr().unwrap().port();
                    passive = Some(data);
                    writeln!(control, "229 Entering Extended Passive Mode (|||{port}|)\r").unwrap();
                } else if command.starts_with("RETR ") {
                    let mut data = passive.take().unwrap().accept().unwrap().0;
                    control.write_all(b"150 opening data\r\n").unwrap();
                    data.write_all(if complete { b"0123456789" } else { b"012" })
                        .unwrap();
                    drop(data);
                    control.write_all(b"226 transfer complete\r\n").unwrap();
                } else if command == "ABOR" {
                    control.write_all(b"226 aborted\r\n").unwrap();
                } else if command == "QUIT" {
                    control.write_all(b"221 bye\r\n").unwrap();
                    break;
                } else {
                    control.write_all(b"500 unsupported\r\n").unwrap();
                }
            }
        }
    });
    (address, thread)
}

fn racing_download_server(destination: PathBuf) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let thread = thread::spawn(move || {
        let (mut control, _) = listener.accept().unwrap();
        control.write_all(b"220 race fixture\r\n").unwrap();
        let mut reader = BufReader::new(control.try_clone().unwrap());
        let mut passive = None;
        loop {
            let mut command = String::new();
            if reader.read_line(&mut command).unwrap() == 0 {
                break;
            }
            let command = command.trim_end();
            if command.starts_with("USER ") {
                control.write_all(b"331 password\r\n").unwrap();
            } else if command.starts_with("PASS ") {
                control.write_all(b"230 logged in\r\n").unwrap();
            } else if command.starts_with("SIZE ") {
                control.write_all(b"213 8\r\n").unwrap();
            } else if command == "EPSV" {
                let data = TcpListener::bind("127.0.0.1:0").unwrap();
                let port = data.local_addr().unwrap().port();
                passive = Some(data);
                writeln!(control, "229 Entering Extended Passive Mode (|||{port}|)\r").unwrap();
            } else if command.starts_with("RETR ") {
                let mut data = passive.take().unwrap().accept().unwrap().0;
                control.write_all(b"150 opening data\r\n").unwrap();
                data.write_all(b"download").unwrap();
                drop(data);
                std::fs::write(&destination, b"concurrent").unwrap();
                control.write_all(b"226 transfer complete\r\n").unwrap();
            } else {
                break;
            }
        }
    });
    (address, thread)
}

fn connection_fields(address: SocketAddr, mode: &[u8], password: &[u8]) -> Vec<Vec<u8>> {
    vec![
        b"127.0.0.1".to_vec(),
        address.port().to_string().into_bytes(),
        b"ftp".to_vec(),
        mode.to_vec(),
        b"user".to_vec(),
        password.to_vec(),
        Vec::new(),
        Vec::new(),
    ]
}

#[test]
fn command_delimiters_are_rejected_before_user_pass_or_path_crosses_the_abi() {
    let unreachable: SocketAddr = "127.0.0.1:9".parse().unwrap();
    for delimiter in [b'\r', b'\n', 0] {
        for field in [4_usize, 5] {
            let mut fields = connection_fields(unreachable, b"passive", b"secret");
            fields.truncate(7);
            fields[field].extend([delimiter, b'N', b'O', b'O', b'P']);
            let refs: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
            let (status, _, error) = invoke(OperationKind::LOCATION_CONNECT, &refs);
            assert_eq!(status, Status::INVALID_ARGUMENT);
            assert!(String::from_utf8_lossy(&error).contains("delimiter"));
        }

        let mut fields = connection_fields(unreachable, b"passive", b"secret");
        fields[7] = vec![b'f', b'i', b'l', b'e', delimiter, b'D', b'E', b'L', b'E'];
        let refs: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
        let (status, _, error) = invoke(OperationKind::LOCATION_BROWSE, &refs);
        assert_eq!(status, Status::INVALID_ARGUMENT);
        assert!(String::from_utf8_lossy(&error).contains("delimiter"));
    }
}

#[test]
fn cancellation_interrupts_a_stalled_control_greeting() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (_control, _) = listener.accept().unwrap();
        thread::sleep(Duration::from_millis(1500));
    });
    let fields = connection_fields(address, b"passive", b"secret");
    let refs: Vec<&[u8]> = fields[..7].iter().map(Vec::as_slice).collect();
    let started = Instant::now();
    let (status, _, error) = invoke_cancel_after(
        OperationKind::LOCATION_CONNECT,
        &refs,
        Duration::from_millis(50),
    );
    assert_eq!(
        status,
        Status::CANCELLED,
        "{}",
        String::from_utf8_lossy(&error)
    );
    assert!(started.elapsed() < Duration::from_millis(1300));
    server.join().unwrap();
}

#[test]
fn passive_mode_never_follows_a_malicious_pasv_host() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (commands_tx, commands_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut control, _) = listener.accept().unwrap();
        control
            .write_all(b"220 malicious PASV fixture\r\n")
            .unwrap();
        let mut reader = BufReader::new(control.try_clone().unwrap());
        loop {
            let mut command = String::new();
            if reader.read_line(&mut command).unwrap() == 0 {
                break;
            }
            let command = command.trim_end().to_owned();
            commands_tx.send(command.clone()).unwrap();
            if command.starts_with("USER ") {
                control.write_all(b"331 password\r\n").unwrap();
            } else if command.starts_with("PASS ") {
                control.write_all(b"230 logged in\r\n").unwrap();
            } else if command == "EPSV" {
                // A PASV fallback could redirect to 203.0.113.7. EPSV-only
                // clients must stop here instead of requesting that address.
                control.write_all(b"500 EPSV unavailable\r\n").unwrap();
                break;
            }
        }
    });
    let fields = connection_fields(address, b"passive", b"secret");
    let refs: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
    let (status, _, _) = invoke(OperationKind::LOCATION_BROWSE, &refs);
    assert_eq!(status, Status::IO);
    server.join().unwrap();
    let commands: Vec<_> = commands_rx.try_iter().collect();
    assert!(commands.iter().any(|command| command == "EPSV"));
    assert!(!commands.iter().any(|command| command == "PASV"));
}

#[test]
fn active_mode_rejects_a_data_connection_from_the_wrong_peer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut control, _) = listener.accept().unwrap();
        control.write_all(b"220 wrong peer fixture\r\n").unwrap();
        let mut reader = BufReader::new(control.try_clone().unwrap());
        let mut active = None;
        loop {
            let mut command = String::new();
            if reader.read_line(&mut command).unwrap() == 0 {
                break;
            }
            let command = command.trim_end();
            if command.starts_with("USER ") {
                control.write_all(b"331 password\r\n").unwrap();
            } else if command.starts_with("PASS ") {
                control.write_all(b"230 logged in\r\n").unwrap();
            } else if let Some(value) = command.strip_prefix("PORT ") {
                let values: Vec<u16> = value.split(',').map(|part| part.parse().unwrap()).collect();
                active = Some(SocketAddr::from((
                    [
                        values[0] as u8,
                        values[1] as u8,
                        values[2] as u8,
                        values[3] as u8,
                    ],
                    values[4] * 256 + values[5],
                )));
                control.write_all(b"200 PORT accepted\r\n").unwrap();
            } else if command == "LIST" {
                let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
                socket
                    .bind(&SockAddr::from(SocketAddr::from(([127, 0, 0, 2], 0))))
                    .unwrap();
                socket.connect(&SockAddr::from(active.unwrap())).unwrap();
                let _wrong_peer: TcpStream = socket.into();
                control.write_all(b"150 opening data\r\n").unwrap();
                thread::sleep(Duration::from_millis(100));
                break;
            }
        }
    });
    let fields = connection_fields(address, b"active", b"secret");
    let refs: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
    let (status, _, error) = invoke(OperationKind::LOCATION_BROWSE, &refs);
    assert_eq!(status, Status::IO);
    assert!(String::from_utf8_lossy(&error).contains("unexpected peer"));
    server.join().unwrap();
}

#[test]
fn cancellation_interrupts_a_stalled_data_peer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut control, _) = listener.accept().unwrap();
        control.write_all(b"220 stalled data fixture\r\n").unwrap();
        let mut reader = BufReader::new(control.try_clone().unwrap());
        let mut passive = None;
        loop {
            let mut command = String::new();
            if reader.read_line(&mut command).unwrap() == 0 {
                break;
            }
            let command = command.trim_end();
            if command.starts_with("USER ") {
                control.write_all(b"331 password\r\n").unwrap();
            } else if command.starts_with("PASS ") {
                control.write_all(b"230 logged in\r\n").unwrap();
            } else if command == "EPSV" {
                let data = TcpListener::bind("127.0.0.1:0").unwrap();
                let port = data.local_addr().unwrap().port();
                passive = Some(data);
                writeln!(control, "229 Entering Extended Passive Mode (|||{port}|)\r").unwrap();
            } else if command == "LIST" {
                let (_data, _) = passive.take().unwrap().accept().unwrap();
                control.write_all(b"150 opening data\r\n").unwrap();
                thread::sleep(Duration::from_millis(1500));
                break;
            }
        }
    });
    let fields = connection_fields(address, b"passive", b"secret");
    let refs: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
    let started = Instant::now();
    let (status, _, error) = invoke_cancel_after(
        OperationKind::LOCATION_BROWSE,
        &refs,
        Duration::from_millis(100),
    );
    assert_eq!(
        status,
        Status::CANCELLED,
        "{}",
        String::from_utf8_lossy(&error)
    );
    assert!(started.elapsed() < Duration::from_millis(1300));
    server.join().unwrap();
}

#[test]
fn oversized_listing_is_stopped_at_the_configured_bound() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut control, _) = listener.accept().unwrap();
        control
            .write_all(b"220 oversized list fixture\r\n")
            .unwrap();
        let mut reader = BufReader::new(control.try_clone().unwrap());
        let mut passive = None;
        loop {
            let mut command = String::new();
            if reader.read_line(&mut command).unwrap() == 0 {
                break;
            }
            let command = command.trim_end();
            if command.starts_with("USER ") {
                control.write_all(b"331 password\r\n").unwrap();
            } else if command.starts_with("PASS ") {
                control.write_all(b"230 logged in\r\n").unwrap();
            } else if command == "EPSV" {
                let data = TcpListener::bind("127.0.0.1:0").unwrap();
                let port = data.local_addr().unwrap().port();
                passive = Some(data);
                writeln!(control, "229 Entering Extended Passive Mode (|||{port}|)\r").unwrap();
            } else if command == "LIST" {
                let (mut data, _) = passive.take().unwrap().accept().unwrap();
                control.write_all(b"150 opening data\r\n").unwrap();
                let oversized = vec![b'x'; 8 * 1024 * 1024 + 1];
                let _ = data.write_all(&oversized);
                break;
            }
        }
    });
    let fields = connection_fields(address, b"passive", b"secret");
    let refs: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
    let (status, _, error) = invoke(OperationKind::LOCATION_BROWSE, &refs);
    assert_eq!(status, Status::IO);
    assert!(String::from_utf8_lossy(&error).contains("byte limit"));
    server.join().unwrap();
}

#[test]
#[allow(unsafe_code)]
fn ftp_is_an_ordinary_location_plugin() {
    assert_eq!(
        CAPABILITIES,
        capability::LOCATION_BROWSE
            | capability::LOCATION_DOWNLOAD
            | capability::LOCATION_UPLOAD
            | capability::LOCATION_RENAME
            | capability::LOCATION_DELETE
    );
    let host = HostApi {
        header: ApiHeader::for_type::<HostApi>(),
        _reserved: 0,
    };
    let api = unsafe { aardvark_plugin_entry_v0(&host) };
    assert!(!api.is_null());
    let id = unsafe {
        let span = (*api).plugin_id;
        std::str::from_utf8(std::slice::from_raw_parts(span.ptr, span.len)).unwrap()
    };
    assert_eq!(id, PLUGIN_ID);
    assert_eq!(std::mem::size_of::<HostApi>(), 16);
}

#[test]
fn packaged_cdylib_is_discovered_loaded_and_invoked_by_the_plugin_host() {
    let build = tempfile::tempdir().unwrap();
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let status = Command::new(env!("CARGO"))
        .args(["build", "--offline", "--manifest-path"])
        .arg(manifest)
        .args(["--lib", "--target-dir"])
        .arg(build.path().join("target"))
        .status()
        .unwrap();
    assert!(status.success());

    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("ftp");
    fs::create_dir(&package).unwrap();
    fs::copy(
        build
            .path()
            .join("target/debug")
            .join(platform_library_name("aardvark_ftp_plugin")),
        package.join(platform_library_name("aardvark_ftp_plugin")),
    )
    .unwrap();
    fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml"),
        package.join("plugin.toml"),
    )
    .unwrap();

    let discovered = discover(root.path()).unwrap();
    assert_eq!(discovered.len(), 1);
    let loaded = LoadedPlugin::load(&discovered[0]).unwrap();
    assert_eq!(loaded.id(), PLUGIN_ID);

    let (address, server) = scripted_server(Mode::Passive, true);
    let fields = connection_fields(address, b"passive", b"secret");
    let refs: Vec<&[u8]> = fields[..7].iter().map(Vec::as_slice).collect();
    let payload = encode_fields(&refs).unwrap();
    let completion = loaded
        .start(OperationKind::LOCATION_CONNECT, 0, &payload)
        .unwrap()
        .wait();
    assert_eq!(completion.status, Status::OK, "{}", completion.error);
    server.join().unwrap();
}

#[test]
fn browse_crosses_the_native_abi_in_passive_and_real_active_modes() {
    for (mode, name) in [
        (Mode::Passive, b"passive".as_slice()),
        (Mode::Active, b"active"),
    ] {
        let (address, server) = scripted_server(mode, true);
        let fields = connection_fields(address, name, b"secret");
        let refs: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
        let (status, payload, error) = invoke(OperationKind::LOCATION_BROWSE, &refs);
        assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
        assert!(error.is_empty());
        let entries = decode_fields(&payload).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].ends_with(b"hello.txt"));
        server.join().unwrap();
    }
}

#[test]
fn independent_scripted_server_exercises_transfer_mutations_in_both_data_modes() {
    for (mode, typed_mode) in [
        (Mode::Passive, DataMode::Passive),
        (Mode::Active, DataMode::Active),
    ] {
        let store = Arc::new(Mutex::new(HashMap::new()));
        let local = tempfile::tempdir().unwrap();
        let source = local.path().join("source.bin");
        fs::write(&source, b"scripted-transfer").unwrap();

        let (address, server) = scripted_server_with_store(mode, true, Arc::clone(&store));
        let (status, _, error) = invoke_typed_location(LocationRequest::Upload {
            connection: typed_connection_with(address, typed_mode, "secret"),
            local: source.clone(),
            remote: "uploaded.bin".into(),
        });
        assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
        server.join().unwrap();

        let (address, server) = scripted_server_with_store(mode, true, Arc::clone(&store));
        let (status, _, error) = invoke_typed_location(LocationRequest::Rename {
            connection: typed_connection_with(address, typed_mode, "secret"),
            from: "uploaded.bin".into(),
            to: "renamed.bin".into(),
        });
        assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
        server.join().unwrap();

        let destination = local.path().join("destination.bin");
        let (address, server) = scripted_server_with_store(mode, true, Arc::clone(&store));
        let (status, _, error) = invoke_typed_location(LocationRequest::Download {
            connection: typed_connection_with(address, typed_mode, "secret"),
            remote: "renamed.bin".into(),
            local: destination.clone(),
        });
        assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
        assert_eq!(fs::read(&destination).unwrap(), b"scripted-transfer");
        server.join().unwrap();

        let (address, server) = scripted_server_with_store(mode, true, Arc::clone(&store));
        let (status, _, error) = invoke_typed_location(LocationRequest::Delete {
            connection: typed_connection_with(address, typed_mode, "secret"),
            path: "renamed.bin".into(),
            kind: DeleteKind::File,
        });
        assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
        server.join().unwrap();
        assert!(store.lock().unwrap().is_empty());
    }
}

#[test]
fn credential_failure_is_redacted_across_the_native_abi() {
    let (address, server) = scripted_server(Mode::Passive, false);
    let fields = connection_fields(address, b"passive", b"highly-secret-password");
    let refs: Vec<&[u8]> = fields[..7].iter().map(Vec::as_slice).collect();
    let (status, _, error) = invoke(OperationKind::LOCATION_CONNECT, &refs);
    assert_eq!(status, Status::IO);
    let error = String::from_utf8(error).unwrap();
    assert_eq!(error, "FTP authentication rejected");
    assert!(!error.contains("highly-secret-password"));
    server.join().unwrap();
}

struct LibunftpServer {
    _root: TempDir,
    runtime: Option<Runtime>,
    address: SocketAddr,
    certificate: Option<Vec<u8>>,
}

fn scripted_ftps_server() -> (SocketAddr, Vec<u8>, thread::JoinHandle<()>) {
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let certificate = cert.der().to_vec();
    let tls = Arc::new(
        ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(certificate.clone())],
                PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
            )
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut control, _) = listener.accept().unwrap();
        control.write_all(b"220 scripted FTPS ready\r\n").unwrap();
        let mut clear_reader = BufReader::new(control.try_clone().unwrap());
        let mut command = String::new();
        clear_reader.read_line(&mut command).unwrap();
        if command.trim_end() != "AUTH TLS" {
            return;
        }
        control.write_all(b"234 begin TLS\r\n").unwrap();
        let connection = ServerConnection::new(tls).unwrap();
        let mut secured = BufReader::new(StreamOwned::new(connection, control));
        loop {
            command.clear();
            match secured.read_line(&mut command) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let command = command.trim_end();
            let response: &[u8] = if command.starts_with("PBSZ ") || command.starts_with("PROT ") {
                b"200 accepted\r\n"
            } else if command.starts_with("USER ") {
                b"331 password\r\n"
            } else if command.starts_with("PASS ") {
                b"230 logged in\r\n"
            } else if command == "QUIT" {
                b"221 bye\r\n"
            } else {
                b"500 unsupported\r\n"
            };
            if secured.get_mut().write_all(response).is_err() {
                break;
            }
            if command == "QUIT" {
                break;
            }
        }
    });
    (address, certificate, server)
}

impl LibunftpServer {
    fn start() -> Self {
        Self::start_with_tls(false)
    }

    fn start_with_tls(secure: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("seed.txt"), b"seed").unwrap();
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        let path = root.path().to_path_buf();
        let mut builder =
            ServerBuilder::new(Box::new(move || Filesystem::new(path.clone()).unwrap()))
                .passive_ports(49152..=49252);
        let certificate = if secure {
            let rcgen::CertifiedKey { cert, signing_key } =
                rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
            let cert_path = root.path().join("server.cert.pem");
            let key_path = root.path().join("server.key.pem");
            std::fs::write(&cert_path, cert.pem()).unwrap();
            std::fs::write(&key_path, signing_key.serialize_pem()).unwrap();
            builder = builder.ftps(cert_path, key_path);
            Some(cert.der().to_vec())
        } else {
            None
        };
        let server = builder.build().unwrap();
        let runtime = Runtime::new().unwrap();
        runtime.spawn(async move {
            server.listen(address.to_string()).await.unwrap();
        });
        for _ in 0..100 {
            if TcpStream::connect(address).is_ok() {
                return Self {
                    _root: root,
                    runtime: Some(runtime),
                    address,
                    certificate,
                };
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("libunftp did not start");
    }

    fn fields(&self) -> Vec<Vec<u8>> {
        let mut fields = connection_fields(self.address, b"passive", b"ignored");
        if let Some(certificate) = &self.certificate {
            fields[0] = b"localhost".to_vec();
            fields[2] = b"ftps".to_vec();
            fields[6] = certificate.clone();
        }
        fields
    }
}

#[test]
fn explicit_ftps_validates_trust_and_hostname() {
    let server = LibunftpServer::start_with_tls(true);

    let trusted = server.fields();
    let refs: Vec<&[u8]> = trusted[..7].iter().map(Vec::as_slice).collect();
    let (status, payload, error) = invoke(OperationKind::LOCATION_CONNECT, &refs);
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(decode_fields(&payload).unwrap(), [b"FTPS (TLS encrypted)"]);

    let mut untrusted = server.fields();
    untrusted[6].clear();
    let refs: Vec<&[u8]> = untrusted[..7].iter().map(Vec::as_slice).collect();
    let (status, _, error) = invoke(OperationKind::LOCATION_CONNECT, &refs);
    assert_eq!(status, Status::IO);
    assert!(String::from_utf8_lossy(&error).contains("TLS"));

    let mut wrong_hostname = server.fields();
    wrong_hostname[0] = b"127.0.0.1".to_vec();
    let refs: Vec<&[u8]> = wrong_hostname[..7].iter().map(Vec::as_slice).collect();
    let (status, _, error) = invoke(OperationKind::LOCATION_CONNECT, &refs);
    assert_eq!(status, Status::IO);
    assert!(String::from_utf8_lossy(&error).contains("TLS"));
}

#[test]
fn independent_scripted_ftps_server_exercises_success_and_trust_failure() {
    let (address, certificate, server) = scripted_ftps_server();
    let mut fields = connection_fields(address, b"passive", b"secret");
    fields[0] = b"localhost".to_vec();
    fields[2] = b"ftps".to_vec();
    fields[6] = certificate;
    let refs: Vec<&[u8]> = fields[..7].iter().map(Vec::as_slice).collect();
    let (status, _, error) = invoke(OperationKind::LOCATION_CONNECT, &refs);
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    server.join().unwrap();

    let (address, _, server) = scripted_ftps_server();
    let mut fields = connection_fields(address, b"passive", b"secret");
    fields[0] = b"localhost".to_vec();
    fields[2] = b"ftps".to_vec();
    let refs: Vec<&[u8]> = fields[..7].iter().map(Vec::as_slice).collect();
    let (status, _, error) = invoke(OperationKind::LOCATION_CONNECT, &refs);
    assert_eq!(status, Status::IO);
    assert!(String::from_utf8_lossy(&error).contains("TLS"));
    server.join().unwrap();
}

impl Drop for LibunftpServer {
    fn drop(&mut self) {
        self.runtime.take().unwrap().shutdown_background();
    }
}

#[test]
fn typed_location_interface_exercises_all_operations_through_the_stable_abi() {
    let server = LibunftpServer::start();
    let connection = typed_connection(server.address);

    let (status, result, error) = invoke_typed_location(LocationRequest::Connect {
        connection: connection.clone(),
    });
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(
        result,
        Some(LocationResult::Connected {
            display_name: "FTP (UNENCRYPTED)".into(),
        })
    );

    let local_source = server._root.path().join("local-source.bin");
    std::fs::write(&local_source, vec![0x5a; 256 * 1024]).unwrap();
    let (status, result, error) = invoke_typed_location(LocationRequest::Upload {
        connection: connection.clone(),
        local: local_source,
        remote: "uploaded.bin".into(),
    });
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(result, Some(LocationResult::Completed));

    let (status, result, error) = invoke_typed_location(LocationRequest::Rename {
        connection: connection.clone(),
        from: "uploaded.bin".into(),
        to: "renamed.bin".into(),
    });
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(result, Some(LocationResult::Completed));

    let destination = server._root.path().join("downloaded.bin");
    let (status, result, error) = invoke_typed_location(LocationRequest::Download {
        connection: connection.clone(),
        remote: "renamed.bin".into(),
        local: destination.clone(),
    });
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(result, Some(LocationResult::Completed));
    assert_eq!(std::fs::read(&destination).unwrap(), vec![0x5a; 256 * 1024]);

    let (status, result, error) = invoke_typed_location(LocationRequest::Browse {
        connection: connection.clone(),
        path: String::new(),
    });
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    let Some(LocationResult::Browse { entries }) = result else {
        panic!("browse did not return typed entries");
    };
    assert!(entries.iter().any(|line| line.ends_with("renamed.bin")));

    let (status, result, error) = invoke_typed_location(LocationRequest::Delete {
        connection,
        path: "renamed.bin".into(),
        kind: DeleteKind::File,
    });
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(result, Some(LocationResult::Completed));
}

#[test]
fn replace_publication_is_one_rename_and_preserves_a_late_destination_on_rejection() {
    for overwrites_on_rename in [true, false] {
        let server = publication_race_server(overwrites_on_rename, CleanupBehavior::Delete);
        let local = tempfile::tempdir().unwrap();
        let source = local.path().join("source.bin");
        fs::write(&source, b"replacement").unwrap();

        let (status, _, error) = invoke_typed_location(LocationRequest::Upload {
            connection: typed_connection_with(server.address, DataMode::Passive, "secret"),
            local: source,
            remote: "destination.bin".into(),
        });

        if overwrites_on_rename {
            assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
            assert_eq!(
                server.store.lock().unwrap().get("destination.bin").unwrap(),
                b"replacement"
            );
        } else {
            assert_eq!(status, Status::IO);
            assert_eq!(
                server.store.lock().unwrap().get("destination.bin").unwrap(),
                b"late destination"
            );
        }
        server.thread.join().unwrap();
        assert!(
            server
                .store
                .lock()
                .unwrap()
                .keys()
                .all(|path| !path.contains(".partial")),
            "remote staging remained after RNTO outcome"
        );
    }
}

#[test]
fn publication_reports_remote_staging_cleanup_failures() {
    for cleanup_behavior in [
        CleanupBehavior::RejectDelete,
        CleanupBehavior::DropConnection,
    ] {
        let server = publication_race_server(false, cleanup_behavior);
        let local = tempfile::tempdir().unwrap();
        let source = local.path().join("source.bin");
        fs::write(&source, b"replacement").unwrap();

        let (status, _, error) = invoke_typed_location(LocationRequest::Upload {
            connection: typed_connection_with(server.address, DataMode::Passive, "secret"),
            local: source,
            remote: "destination.bin".into(),
        });

        assert_eq!(status, Status::IO);
        let error = String::from_utf8_lossy(&error);
        assert!(error.contains("FTP publish upload failed"), "{error}");
        assert!(error.contains("remote staging cleanup failed"), "{error}");
        server.thread.join().unwrap();
        let store = server.store.lock().unwrap();
        assert_eq!(
            store.get("destination.bin").unwrap(),
            b"late destination",
            "failed cleanup must not disturb the concurrently published target"
        );
        assert!(
            store.keys().any(|path| path.contains(".partial")),
            "a reported cleanup failure must honestly leave the staging file observable"
        );
    }
}

#[test]
fn cancelled_transfers_clean_partials_and_retry_from_zero() {
    let server = LibunftpServer::start();

    let upload_source = server._root.path().join("cancel-source.bin");
    std::fs::write(&upload_source, vec![0x33; 4 * 1024 * 1024]).unwrap();
    let upload = LocationRequest::Upload {
        connection: typed_connection(server.address),
        local: upload_source,
        remote: "cancel-upload.bin".into(),
    };
    let (status, _, _) = invoke_cancel_typed_location_on_progress(upload.clone());
    assert_eq!(status, Status::CANCELLED);
    assert!(!server._root.path().join("cancel-upload.bin").exists());
    assert!(
        std::fs::read_dir(server._root.path())
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".partial"))
    );

    let (status, _, error) = invoke_typed_location(upload);
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(
        std::fs::metadata(server._root.path().join("cancel-upload.bin"))
            .unwrap()
            .len(),
        4 * 1024 * 1024
    );

    let destination = server._root.path().join("cancel-download.bin");
    let download = LocationRequest::Download {
        connection: typed_connection(server.address),
        remote: "cancel-upload.bin".into(),
        local: destination.clone(),
    };
    let (status, _, _) = invoke_cancel_typed_location_on_progress(download.clone());
    assert_eq!(status, Status::CANCELLED);
    assert!(!destination.exists());
    assert!(
        std::fs::read_dir(server._root.path())
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".partial"))
    );

    let (status, _, error) = invoke_typed_location(download);
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(
        std::fs::metadata(destination).unwrap().len(),
        4 * 1024 * 1024
    );
}

#[test]
fn interrupted_download_cleans_up_and_reconnect_retry_starts_from_zero() {
    let (address, server) = interrupted_download_server();
    let temporary = tempfile::tempdir().unwrap();
    let destination = temporary.path().join("retried.bin");
    let download = LocationRequest::Download {
        connection: typed_connection_with(address, DataMode::Passive, "secret"),
        remote: "remote.bin".into(),
        local: destination.clone(),
    };

    let (status, _, error) = invoke_typed_location(download.clone());
    assert_eq!(status, Status::IO);
    assert!(String::from_utf8_lossy(&error).contains("advertised size"));
    assert!(!destination.exists());
    assert!(std::fs::read_dir(temporary.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".partial")
    }));

    let (status, _, error) = invoke_typed_location(download);
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(std::fs::read(destination).unwrap(), b"0123456789");
    server.join().unwrap();
}

#[test]
fn concurrent_destination_creation_is_never_clobbered() {
    let temporary = tempfile::tempdir().unwrap();
    let destination = temporary.path().join("race.bin");
    let (address, server) = racing_download_server(destination.clone());
    let download = LocationRequest::Download {
        connection: typed_connection_with(address, DataMode::Passive, "secret"),
        remote: "remote.bin".into(),
        local: destination.clone(),
    };

    let (status, _, error) = invoke_typed_location(download);
    assert_eq!(status, Status::IO);
    assert_eq!(std::fs::read(&destination).unwrap(), b"concurrent");
    assert!(
        std::fs::read_dir(temporary.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".partial")
        }),
        "{}",
        String::from_utf8_lossy(&error)
    );
    server.join().unwrap();
}

#[cfg(unix)]
#[test]
fn unix_download_destinations_preserve_non_unicode_native_paths() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let store = Arc::new(Mutex::new(HashMap::from([(
        "remote.bin".to_owned(),
        b"native-path".to_vec(),
    )])));
    let local = tempfile::tempdir().unwrap();
    let destination = local
        .path()
        .join(OsString::from_vec(b"non-utf8-\xff.bin".to_vec()));
    let (address, server) = scripted_server_with_store(Mode::Passive, true, Arc::clone(&store));

    let (status, _, error) = invoke_typed_location(LocationRequest::Download {
        connection: typed_connection_with(address, DataMode::Passive, "secret"),
        remote: "remote.bin".into(),
        local: destination.clone(),
    });
    assert_eq!(status, Status::OK, "{}", String::from_utf8_lossy(&error));
    assert_eq!(fs::read(destination).unwrap(), b"native-path");
    server.join().unwrap();
}
