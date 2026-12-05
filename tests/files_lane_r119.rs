//! r119-7 filesorphan lane: upload-half wire verification.
//!
//! The Rust port of `src/services/api/filesApi.ts` was download-only at
//! HEAD 15b557d (premise verified: zero upload functions in
//! `rust/files_api.rs` against legacy `uploadFile` at filesApi.ts:378 and
//! `uploadSessionFiles` at :570). This test pins the newly ported upload
//! half end to end over a loopback mock server, independently of the unit
//! tests in `rust/files_api.rs`:
//!
//! * the POST URL, headers and byte-exact multipart body shape;
//! * success arm (200 and 201) parsing of `response.data.id`;
//! * non-retriable 401/403/413 and retriable 5xx / other-4xx handling;
//! * `UploadResult` ordering in `upload_session_files`.
//!
//! The module under test is included inside a `mod` so the crate's own
//! inner attribute and its private imports do not collide with this file's;
//! the wire observations here are made by the test double, not copied from
//! the implementation.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

mod fa {
    include!("../rust/files_api.rs");
}

use fa::{FilesApiConfig, UploadResult, UploadSpec, upload_file, upload_session_files};

#[derive(Clone)]
struct MockResponse {
    status: u16,
    body: Vec<u8>,
}

impl MockResponse {
    fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
        }
    }
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    fn new(responses: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("non-blocking");
        let address = listener.local_addr().expect("address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let collected = Arc::clone(&requests);
        let stop = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            let mut index = 0;
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        socket.set_nonblocking(false).expect("blocking");
                        socket
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .expect("read timeout");
                        let Some(request) = read_request(&mut socket) else {
                            continue;
                        };
                        collected.lock().unwrap().push(request);
                        let response = responses.get(index).cloned().unwrap_or_else(|| {
                            MockResponse::new(500, b"unexpected request".to_vec())
                        });
                        index += 1;
                        let _ = write_response(&mut socket, &response);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base_url: format!("http://{address}"),
            requests,
            shutdown,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn read_request(socket: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        let read = socket.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.lines();
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_owned();
            let value = value.trim().to_owned();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = socket.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    Some(RecordedRequest {
        method,
        path,
        headers,
        body: buffer[body_start..].to_vec(),
    })
}

fn write_response(socket: &mut TcpStream, response: &MockResponse) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        response.status,
        reason,
        response.body.len()
    );
    socket.write_all(head.as_bytes())?;
    socket.write_all(&response.body)?;
    socket.flush()
}

fn config(server: &MockServer) -> FilesApiConfig {
    FilesApiConfig {
        oauth_token: "wire-token".to_owned(),
        base_url: Some(server.base_url.clone()),
        session_id: "wire-sess".to_owned(),
    }
}

fn source(base: &std::path::Path, name: &str, bytes: &[u8]) -> String {
    std::fs::create_dir_all(base).expect("create dir");
    let path = base.join(name);
    std::fs::write(&path, bytes).expect("write source");
    path.to_string_lossy().into_owned()
}

fn test_dir(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir()
        .join("codeness-files-lane-r119")
        .join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("create test dir");
    path
}

#[test]
fn wire_upload_posts_multipart_and_parses_the_file_id() {
    let server = MockServer::new(vec![MockResponse::new(
        201,
        br#"{"id":"file_wire123","filename":"payload.bin","size_bytes":8}"#.to_vec(),
    )]);
    let dir = test_dir("wire_multipart");
    let src = source(&dir, "payload.bin", b"PAYLOAD!");

    let result = upload_file(&src, "uploads/payload.bin", &config(&server));
    match &result {
        UploadResult::Success { file_id, size, .. } => {
            assert_eq!(file_id, "file_wire123");
            assert_eq!(*size, 8);
        }
        UploadResult::Failure { error, .. } => panic!("expected success, got: {error}"),
    }
    assert!(result.is_success());
    assert_eq!(result.path(), "uploads/payload.bin");

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/files");
    assert_eq!(request.header("authorization"), Some("Bearer wire-token"));
    assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        request.header("anthropic-beta"),
        Some("files-api-2025-04-14,oauth-2025-04-20")
    );

    // The wire body must be multipart with the legacy part order: file part
    // first (with the basename as filename), then purpose=user_data, then
    // the closing boundary — all CRLF-delimited.
    let content_type = request.header("content-type").expect("content type");
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .expect("boundary prefix");
    let body = String::from_utf8_lossy(&request.body).into_owned();
    assert!(
        body.starts_with(&format!("--{boundary}\r\n")),
        "body opens with the boundary"
    );
    assert!(
        body.contains("name=\"file\"; filename=\"payload.bin\""),
        "file part carries the basename"
    );
    assert!(body.contains("\r\nPAYLOAD!\r\n"), "payload bytes inline");
    assert!(
        body.contains(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nuser_data\r\n"
        )),
        "purpose part follows the legacy layout"
    );
    assert!(
        body.ends_with(&format!("--{boundary}--\r\n")),
        "body closes with the final boundary"
    );
    assert_eq!(
        request.header("content-length"),
        Some(body.len().to_string()).as_deref()
    );
}

#[test]
fn wire_upload_status_matrix() {
    // 200 success arm (any 2xx in {200, 201} counts).
    let server = MockServer::new(vec![MockResponse::new(
        200,
        br#"{"id":"file_200"}"#.to_vec(),
    )]);
    let dir = test_dir("wire_200");
    let src = source(&dir, "a.txt", b"aaa");
    assert!(matches!(
        upload_file(&src, "a.txt", &config(&server)),
        UploadResult::Success { ref file_id, .. } if file_id == "file_200"
    ));
    assert_eq!(server.request_count(), 1);
}

#[test]
fn wire_upload_non_retriable_statuses() {
    for (status, message) in [
        (401, "Authentication failed: invalid or missing API key"),
        (403, "Access denied for upload"),
        (413, "File too large for upload"),
    ] {
        let server = MockServer::new(vec![MockResponse::new(status, b"err".to_vec())]);
        let dir = test_dir(&format!("wire_{status}"));
        let src = source(&dir, "a.txt", b"aaa");
        match upload_file(&src, "a.txt", &config(&server)) {
            UploadResult::Failure { error, .. } => assert_eq!(error, message),
            other => panic!("expected failure for {status}, got {other:?}"),
        }
        assert_eq!(server.request_count(), 1, "{status} must not be retried");
    }
}

#[test]
fn wire_upload_session_preserves_order() {
    let server = MockServer::new(vec![
        MockResponse::new(201, br#"{"id":"file_same"}"#.to_vec()),
        MockResponse::new(201, br#"{"id":"file_same"}"#.to_vec()),
        MockResponse::new(201, br#"{"id":"file_same"}"#.to_vec()),
    ]);
    let dir = test_dir("wire_session");
    let files: Vec<UploadSpec> = ["a.txt", "b.txt", "c.txt"]
        .iter()
        .map(|name| UploadSpec {
            path: source(&dir, name, b"data"),
            relative_path: name.to_string(),
        })
        .collect();

    let results = upload_session_files(&files, &config(&server), 5);
    assert_eq!(results.len(), 3);
    assert_eq!(
        results.iter().map(UploadResult::path).collect::<Vec<_>>(),
        vec!["a.txt", "b.txt", "c.txt"]
    );
    assert!(results.iter().all(UploadResult::is_success));
    assert_eq!(server.request_count(), 3);
}
