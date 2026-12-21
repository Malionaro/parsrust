//! Relay server + client helpers for connections across NAT/firewalls
//! (Parsec-style relay). Pure std networking — runs identically on
//! Windows and Linux (e.g. a small VPS): `parsrust relay --listen 0.0.0.0:47998`.
//!
//! Flow: the host keeps one outbound signaling connection to the relay
//! (`{"register":"<code>"}`); a client connects (`{"join":"<code>"}`) and
//! the relay answers both sides with `paired` and then transparently
//! splices the two TCP streams (the host splices to its own loopback
//! listener, so the ParsRust protocol above the splice is unchanged).
//! UDP media packets travel with a 12-byte relay header
//! (`PSRR` + code u32 LE + role u8 + padding); the relay learns both
//! endpoints from their first packets and forwards payloads between
//! them. The relay itself never sees decrypted content when protocol
//! v2 (Noise-IK) is used end-to-end between host and client.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const RELAY_MAGIC: &[u8; 4] = b"PSRR";
pub const RELAY_HEADER_LEN: usize = 12;
pub const ROLE_HOST: u8 = 1;
pub const ROLE_CLIENT: u8 = 2;

/// Parse + validate a numeric relay code (e.g. "424242").
pub fn parse_relay_code(code: &str) -> Result<u32> {
    let trimmed = code.trim();
    let value: u32 = trimmed
        .parse()
        .with_context(|| format!("--relay-code muss numerisch sein (z.B. 424242), war '{code}'"))?;
    anyhow::ensure!(value > 0, "--relay-code muss > 0 sein");
    Ok(value)
}

/// Wrap a UDP payload with the relay header.
pub fn wrap(code: u32, role: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(RELAY_HEADER_LEN + payload.len());
    out.extend_from_slice(RELAY_MAGIC);
    out.extend_from_slice(&code.to_le_bytes());
    out.push(role);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(payload);
    out
}

/// Parse the relay header; returns (code, role, payload).
pub fn parse_header(data: &[u8]) -> Option<(u32, u8, &[u8])> {
    if data.len() < RELAY_HEADER_LEN || &data[0..4] != RELAY_MAGIC {
        return None;
    }
    let code = u32::from_le_bytes(data[4..8].try_into().ok()?);
    Some((code, data[8], &data[RELAY_HEADER_LEN..]))
}

/// Read one `\n`-terminated line byte-by-byte (never over-reads past the
/// newline, so the stream can be spliced/handed over afterwards).
pub fn read_line_exact(stream: &mut TcpStream, max: usize) -> Result<String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte)?;
        if n == 0 {
            bail!("Verbindung vom Relay geschlossen");
        }
        buf.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
        if buf.len() > max {
            bail!("Relay-Antwort zu lang (> {max} Byte)");
        }
    }
    Ok(String::from_utf8_lossy(&buf).trim().to_string())
}

/// Client side: connect to the relay, join `code`, and return the spliced
/// stream once the host is paired. Used for both the TOFU probe and the
/// main control connection (each burns one pairing; the host agent
/// re-registers after every splice).
pub fn relay_join(relay_addr: &str, code: &str, timeout: Duration) -> Result<TcpStream> {
    let addr: SocketAddr = relay_addr
        .to_socket_addrs()
        .with_context(|| format!("Relay-Adresse '{relay_addr}' nicht aufloesbar"))?
        .next()
        .context("Relay-Adresse aufgeloest zu nichts")?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .with_context(|| format!("Relay-Verbindung zu {addr} fehlgeschlagen"))?;
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    stream
        .write_all(format!("{{\"join\":\"{code}\"}}\n").as_bytes())
        .context("Relay-Join senden fehlgeschlagen")?;
    let line = read_line_exact(&mut stream, 512)?;
    if line.contains("paired") {
        Ok(stream)
    } else {
        bail!("Relay lehnt ab: {line}")
    }
}

struct WaitingHost {
    stream: TcpStream,
    paired: Arc<(Mutex<bool>, Condvar)>,
}

/// Run the relay server forever (TCP signaling + UDP forwarding on the
/// same port). Ctrl-C / process kill stops it.
pub fn run_relay(listen: &str) -> Result<()> {
    let addr: SocketAddr = listen
        .to_socket_addrs()
        .with_context(|| format!("Relay-Listen-Adresse '{listen}' nicht aufloesbar"))?
        .next()
        .context("Relay-Listen-Adresse aufgeloest zu nichts")?;
    let udp = UdpSocket::bind(addr)
        .with_context(|| format!("Relay-UDP-Bind {addr} fehlgeschlagen"))?;
    let listener = TcpListener::bind(addr)
        .with_context(|| format!("Relay-TCP-Bind {addr} fehlgeschlagen"))?;
    println!("ParsRust Relay (TCP-Signaling + UDP-Weiterleitung)");
    println!("  Adresse : {addr}");
    println!("  Start   : Host: parsrust host --relay {addr} --relay-code 424242");
    println!("            Client: parsrust client --relay {addr} --relay-code 424242 --pin <PIN>");
    std::io::stdout().flush().ok();

    let udp_thread = {
        let udp = Arc::new(udp);
        std::thread::spawn(move || udp_loop(udp))
    };
    let _ = udp_thread;

    let hosts: Arc<Mutex<HashMap<String, WaitingHost>>> = Arc::new(Mutex::new(HashMap::new()));
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                let hosts = hosts.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle_signaling(stream, hosts) {
                        eprintln!("relay: signaling error: {e}");
                    }
                });
            }
            Err(e) => eprintln!(" relay accept: {e}"),
        }
    }
    Ok(())
}

fn handle_signaling(mut stream: TcpStream, hosts: Arc<Mutex<HashMap<String, WaitingHost>>>) -> Result<()> {
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(Duration::from_secs(15))).ok();
    // Signaling: exactly one JSON line, read byte-by-byte (no over-read).
    let line = read_line_exact(&mut stream, 512)?;
    let json: serde_json::Value =
        serde_json::from_str(&line).context("Relay: ungueltige Signaling-Nachricht")?;

    if let Some(code) = json.get("register").and_then(|v| v.as_str()) {
        let code = code.to_string();
        let paired = Arc::new((Mutex::new(false), Condvar::new()));
        let host_write = stream.try_clone()?;
        hosts.lock().unwrap().insert(
            code.clone(),
            WaitingHost {
                stream: host_write,
                paired: paired.clone(),
            },
        );
        println!("relay: host registriert fuer Code {code}");
        std::io::stdout().flush().ok();
        // Park until a client joins (must NOT read from the stream: the
        // splice threads own the socket after pairing).
        let (lock, cvar) = &*paired;
        let mut done = lock.lock().unwrap();
        while !*done {
            done = cvar.wait(done).unwrap();
        }
        return Ok(());
    }

    if let Some(code) = json.get("join").and_then(|v| v.as_str()) {
        let code = code.to_string();
        let host = hosts.lock().unwrap().remove(&code);
        let Some(host) = host else {
            let _ = stream.write_all(b"{\"error\":\"no host registered for this code\"}\n");
            bail!("join for unknown code {code}");
        };
        let mut host_stream = host.stream;
        // Notify both sides, set the host handler's wakeup flag, splice.
        let _ = host_stream.write_all(b"paired\n");
        let _ = stream.write_all(b"paired\n");
        {
            let (lock, cvar) = &*host.paired;
            let mut done = lock.lock().unwrap();
            *done = true;
            cvar.notify_all();
        }
        println!("relay: Code {code} gepaart, Splice aktiv");
        std::io::stdout().flush().ok();
        let mut host_read = host_stream.try_clone()?;
        let mut host_write = host_stream;
        let mut client_read = stream.try_clone()?;
        let mut client_write = stream;
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut host_read, &mut client_write);
            let _ = client_write.flush();
        });
        let _ = std::io::copy(&mut client_read, &mut host_write);
        let _ = host_write.flush();
        println!("relay: Code {code} Verbindung beendet");
        std::io::stdout().flush().ok();
        return Ok(());
    }

    let _ = stream.write_all(b"{\"error\":\"expected register or join\"}\n");
    bail!("unknown signaling message: {line}")
}

fn udp_loop(socket: Arc<UdpSocket>) {
    let mut endpoints: HashMap<(u32, u8), SocketAddr> = HashMap::new();
    let mut buf = vec![0u8; 65535];
    loop {
        let (n, src) = match socket.recv_from(&mut buf) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let Some((code, role, payload)) = parse_header(&buf[..n]) else {
            continue;
        };
        endpoints.insert((code, role), src);
        let peer_role = if role == ROLE_HOST { ROLE_CLIENT } else { ROLE_HOST };
        if !payload.is_empty() {
            if let Some(peer) = endpoints.get(&(code, peer_role)).copied() {
                let _ = socket.send_to(payload, peer);
            }
        }
    }
}

/// Splice two TCP streams bidirectionally in background threads, shutting down
/// write halves cleanly when either direction hits EOF.
pub fn splice_tcp(a: TcpStream, b: TcpStream) {
    let mut a_read = match a.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut b_write = match b.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut b_read = b;
    let mut a_write = a;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut a_read, &mut b_write);
        let _ = b_write.flush();
        let _ = b_write.shutdown(std::net::Shutdown::Write);
    });
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut b_read, &mut a_write);
        let _ = a_write.flush();
        let _ = a_write.shutdown(std::net::Shutdown::Write);
    });
}

/// Host-side background agent: keeps one outbound signaling connection to the
/// relay registered for `code`. Whenever a client pairs, the relay stream is
/// spliced to `127.0.0.1:<local_port>` and the agent immediately re-registers
/// so subsequent connections (e.g. TOFU probe followed by main session) succeed.
pub fn spawn_host_agent(
    relay_addr: String,
    code: String,
    local_port: u16,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            let resolved = match relay_addr.to_socket_addrs().ok().and_then(|mut it| it.next()) {
                Some(a) => a,
                None => {
                    eprintln!("Relay-Agent: Adresse '{relay_addr}' nicht aufloesbar");
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            let mut stream = match TcpStream::connect_timeout(&resolved, Duration::from_secs(5)) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Relay-Agent: Verbindung zu {resolved} fehlgeschlagen: {e}");
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            let _ = stream.set_nodelay(true);
            // Periodic wakeups so `stop` is observed even while waiting for a client.
            let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
            if let Err(e) = stream.write_all(format!("{{\"register\":\"{code}\"}}\n").as_bytes()) {
                eprintln!("Relay-Agent: Registrierung senden fehlgeschlagen: {e}");
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            let _ = stream.flush();
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            let mut paired = false;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                match stream.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => {
                        buf.push(byte[0]);
                        if byte[0] == b'\n' {
                            let line = String::from_utf8_lossy(&buf).trim().to_string();
                            if line.contains("paired") {
                                paired = true;
                            } else {
                                eprintln!("Relay-Agent: unerwartete Antwort: {line}");
                            }
                            break;
                        }
                        if buf.len() > 512 {
                            break;
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::TimedOut
                            || e.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
            if !paired {
                continue;
            }
            let _ = stream.set_read_timeout(None);
            let local_addr = SocketAddr::from(([127, 0, 0, 1], local_port));
            match TcpStream::connect_timeout(&local_addr, Duration::from_secs(5)) {
                Ok(local) => {
                    let _ = local.set_nodelay(true);
                    splice_tcp(stream, local);
                }
                Err(e) => {
                    eprintln!("Relay-Agent: lokaler Host-Port {local_addr} nicht erreichbar: {e}");
                }
            }
        }
    })
}

/// Bind a relay server on `listen` (TCP+UDP same port) and return the bound
/// address plus the server loop. Exposed for integration tests.
#[cfg(test)]
fn start_relay_in_background(listen: &str) -> SocketAddr {
    let addr: SocketAddr = listen.to_socket_addrs().unwrap().next().unwrap();
    let udp = Arc::new(UdpSocket::bind(addr).unwrap());
    let bound = udp.local_addr().unwrap();
    let listener = TcpListener::bind(bound).unwrap();
    let udp_c = udp.clone();
    std::thread::spawn(move || udp_loop(udp_c));
    let hosts: Arc<Mutex<HashMap<String, WaitingHost>>> = Arc::new(Mutex::new(HashMap::new()));
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            if let Ok(stream) = conn {
                let hosts = hosts.clone();
                std::thread::spawn(move || {
                    let _ = handle_signaling(stream, hosts);
                });
            }
        }
    });
    bound
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_parse_roundtrip() {
        let wrapped = wrap(424242, ROLE_HOST, b"hello-video");
        let (code, role, payload) = parse_header(&wrapped).unwrap();
        assert_eq!(code, 424242);
        assert_eq!(role, ROLE_HOST);
        assert_eq!(payload, b"hello-video");
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse_header(b"PSR2short").is_none());
        assert!(parse_header(b"XXXX\x01\x00\x00\x00\x01\x00\x00\x00data").is_none());
        assert!(parse_relay_code("abc").is_err());
        assert_eq!(parse_relay_code("424242").unwrap(), 424242);
    }

    #[test]
    fn relay_tcp_splice_and_udp_forward_roundtrip() {
        let relay_addr = start_relay_in_background("127.0.0.1:0");
        let relay_str = relay_addr.to_string();

        // Fake local host listener that echoes back one line.
        let local_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let local_port = local_listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = local_listener.accept() {
                let mut buf = [0u8; 5];
                if s.read_exact(&mut buf).is_ok() {
                    let _ = s.write_all(&buf);
                }
            }
        });

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _agent = spawn_host_agent(relay_str.clone(), "424242".into(), local_port, stop.clone());
        std::thread::sleep(Duration::from_millis(150));

        // TCP join + echo through splice
        let mut client_tcp = relay_join(&relay_str, "424242", Duration::from_secs(3)).unwrap();
        client_tcp.write_all(b"HELLO").unwrap();
        let mut echo = [0u8; 5];
        client_tcp.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"HELLO");

        // UDP punch from client + data from host
        let client_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        client_udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let host_udp = UdpSocket::bind("127.0.0.1:0").unwrap();

        let punch = wrap(424242, ROLE_CLIENT, b"");
        client_udp.send_to(&punch, relay_addr).unwrap();
        std::thread::sleep(Duration::from_millis(50));

        let pkt = wrap(424242, ROLE_HOST, b"frame-1");
        host_udp.send_to(&pkt, relay_addr).unwrap();

        let mut recv_buf = [0u8; 128];
        let (n, src) = client_udp.recv_from(&mut recv_buf).unwrap();
        assert_eq!(src, relay_addr);
        assert_eq!(&recv_buf[..n], b"frame-1");

        stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}
