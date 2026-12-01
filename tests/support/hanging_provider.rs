use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(super) struct HangingProvider {
    pub(super) address: String,
    received: Receiver<()>,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl HangingProvider {
    pub(super) fn start(marker: &'static str) -> Self {
        assert!(!marker.is_empty());
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (notify, received) = mpsc::channel();
        let (stop, stopping) = mpsc::channel();
        let worker = thread::spawn(move || {
            loop {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        socket.set_nonblocking(false).unwrap();
                        socket
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        if read_http_request(&mut socket).is_some_and(|body| {
                            body.windows(marker.len())
                                .any(|part| part == marker.as_bytes())
                        }) {
                            let _ = notify.send(());
                            // Keep the marked request unanswered even after the prompt returns.
                            let _ = stopping.recv();
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if stopping.recv_timeout(Duration::from_millis(10)).is_ok() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
                if stopping.try_recv().is_ok() {
                    break;
                }
            }
        });
        Self {
            address,
            received,
            stop,
            worker: Some(worker),
        }
    }

    pub(super) fn received_turn(&self) -> bool {
        self.received.try_recv().is_ok()
    }
}

impl Drop for HangingProvider {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(super) fn read_http_request(socket: &mut TcpStream) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = socket.read(&mut chunk).ok()?;
        if count == 0 {
            return None;
        }
        data.extend_from_slice(&chunk[..count]);
        if let Some(at) = data.windows(4).position(|part| part == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let headers = String::from_utf8_lossy(&data[..header_end]);
    match headers.split_ascii_whitespace().next()? {
        "POST" => {}
        "HEAD" => {
            socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .ok()?;
            return None;
        }
        _ => return None,
    }
    let length: usize = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") {
            value.trim().parse().ok()
        } else {
            None
        }
    })?;
    let body_end = header_end.checked_add(length)?;
    while data.len() < body_end {
        let count = socket.read(&mut chunk).ok()?;
        if count == 0 {
            return None;
        }
        data.extend_from_slice(&chunk[..count]);
    }
    Some(data[header_end..body_end].to_vec())
}
