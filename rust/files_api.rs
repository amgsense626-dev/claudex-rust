#[allow(dead_code)]
// Port of `src/services/api/filesApi.ts` (download + upload halves) plus the
// `--file` startup consumer from `src/main.tsx:1311-1335`.
//
// The consumer is not wired into the Rust CLI yet, so every item here is
// currently unreachable from `main.rs`; the module is registered only so the
// crate type-checks it.
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

// `filesApi.ts:27-28`
/// Files API is in beta. `oauth-2025-04-20` enables Bearer OAuth on public-api
/// routes (`auth.py`: "oauth_auth" not in beta_versions → 404).
pub const FILES_API_BETA_HEADER: &str = "files-api-2025-04-14,oauth-2025-04-20";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// `filesApi.ts:36`
pub const DEFAULT_API_BASE_URL: &str = "https://api.anthropic.com";

// `filesApi.ts:80-82`
pub const MAX_RETRIES: u32 = 3;
pub const BASE_DELAY_MS: u64 = 500;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_FILE_SIZE_BYTES: u64 = 500 * 1024 * 1024;

// `filesApi.ts:270`
pub const DEFAULT_CONCURRENCY: usize = 5;

/// Per-request timeout (`filesApi.ts:152`, 60s for large files).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Per-request timeout (`filesApi.ts:466`, 120s for uploads).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

// `main.tsx:1318`
pub const SESSION_TOKEN_REQUIRED_MESSAGE: &str = "Error: Session token required for file downloads. CLAUDE_CODE_SESSION_ACCESS_TOKEN must be set.";
/// `process.exit(1)` at `main.tsx:1319`.
pub const EXIT_CODE_FAILURE: i32 = 1;

/// `filesApi.ts:52-55`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSpec {
    pub file_id: String,
    pub relative_path: String,
}

/// `filesApi.ts:60-67`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesApiConfig {
    /// OAuth token for authentication (from the session JWT).
    pub oauth_token: String,
    /// Base URL for the API (legacy `baseUrl?`).
    pub base_url: Option<String>,
    /// Session ID for creating session-specific directories.
    pub session_id: String,
}

/// `filesApi.ts:72-78`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadResult {
    pub file_id: String,
    pub path: String,
    pub success: bool,
    pub error: Option<String>,
    pub bytes_written: Option<u64>,
}

/// `filesApi.ts:354-365` — the upload result discriminated union. The success
/// arm carries the API file id and byte size; the failure arm carries the
/// legacy error message.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum UploadResult {
    Success {
        path: String,
        file_id: String,
        size: u64,
    },
    Failure {
        path: String,
        error: String,
    },
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl UploadResult {
    /// The relative path this result reports, mirroring legacy `UploadResult.path`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn path(&self) -> &str {
        match self {
            UploadResult::Success { path, .. } => path,
            UploadResult::Failure { path, .. } => path,
        }
    }

    pub fn is_success(&self) -> bool {
        matches!(self, UploadResult::Success { .. })
    }
}

/// One file handed to [`upload_session_files`]. The struct field `path`
/// is the local absolute path to read; `relative_path` is the name sent as
/// the multipart filename (`path.basename(relativePath)`, `filesApi.ts:427`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct UploadSpec {
    pub path: String,
    pub relative_path: String,
}

/// Legacy throws plain `Error`s with these messages; keeping the message as the
/// only payload makes the non-retriable paths separable from retry outcomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesApiError {
    pub message: String,
}

impl FilesApiError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for FilesApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for FilesApiError {}

/// `filesApi.ts:87`
#[derive(Debug)]
enum RetryOutcome<T> {
    Done(T),
    Retry(Option<String>),
}

/// `filesApi.ts:80-81` with the delay injectable so tests can pin the schedule.
#[derive(Debug, Clone)]
struct DownloadRetryPolicy {
    max_retries: u32,
    base_delay: Duration,
}

impl Default for DownloadRetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: MAX_RETRIES,
            base_delay: Duration::from_millis(BASE_DELAY_MS),
        }
    }
}

impl DownloadRetryPolicy {
    /// `filesApi.ts:116` — `BASE_DELAY_MS * 2^(attempt - 1)`.
    fn delay(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(31);
        self.base_delay.saturating_mul(1u32 << shift)
    }
}

/// `retryWithBackoff` (`filesApi.ts:97-123`) with an injected sleeper.
///
/// `attempt_fn` returns `Ok(Done(..))` on success, `Ok(Retry(err))` for a
/// retriable failure, and `Err(..)` to throw immediately (legacy's non-retriable
/// `throw` inside the attempt callback).
fn retry_with_backoff_with<T, F>(
    operation: &str,
    policy: &DownloadRetryPolicy,
    sleep: &dyn Fn(Duration),
    mut attempt_fn: F,
) -> Result<T, FilesApiError>
where
    F: FnMut(u32) -> Result<RetryOutcome<T>, FilesApiError>,
{
    let mut last_error = String::new();

    for attempt in 1..=policy.max_retries {
        match attempt_fn(attempt)? {
            RetryOutcome::Done(value) => return Ok(value),
            RetryOutcome::Retry(error) => {
                last_error = error.unwrap_or_else(|| "the request did not succeed".to_owned());
            }
        }

        if attempt < policy.max_retries {
            sleep(policy.delay(attempt));
        }
    }

    Err(FilesApiError::new(format!(
        "{operation} failed: {last_error} (after {} attempts; check your network connection and API base URL, or run 'codeness auth status' to verify credentials)",
        policy.max_retries
    )))
}

fn retry_with_backoff<T, F>(
    operation: &str,
    policy: &DownloadRetryPolicy,
    attempt_fn: F,
) -> Result<T, FilesApiError>
where
    F: FnMut(u32) -> Result<RetryOutcome<T>, FilesApiError>,
{
    retry_with_backoff_with(operation, policy, &std::thread::sleep, attempt_fn)
}

/// `getDefaultApiBaseUrl` (`filesApi.ts:32-38`) without touching the process
/// environment. JavaScript `||` treats the empty string as absent.
pub fn default_api_base_url(
    anthropic_base_url: Option<&str>,
    code_api_base_url: Option<&str>,
) -> String {
    anthropic_base_url
        .filter(|value| !value.is_empty())
        .or_else(|| code_api_base_url.filter(|value| !value.is_empty()))
        .unwrap_or(DEFAULT_API_BASE_URL)
        .to_owned()
}

/// Environment-reading wrapper around [`default_api_base_url`].
pub fn get_default_api_base_url() -> String {
    let anthropic = std::env::var("ANTHROPIC_BASE_URL").ok();
    let code_api = std::env::var("CLAUDE_CODE_API_BASE_URL").ok();
    default_api_base_url(anthropic.as_deref(), code_api.as_deref())
}

/// `const baseUrl = config.baseUrl || getDefaultApiBaseUrl()` (`filesApi.ts:136`).
/// Exposed for tests: an empty configured base is falsy in legacy.
pub fn resolve_api_base_url(config_base_url: Option<&str>, default_base_url: &str) -> String {
    config_base_url
        .filter(|value| !value.is_empty())
        .unwrap_or(default_base_url)
        .to_owned()
}

/// `filesApi.ts:139-143` — exact header names and values for the content GET.
pub fn files_api_headers(oauth_token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_owned(), format!("Bearer {oauth_token}")),
        ("anthropic-version".to_owned(), ANTHROPIC_VERSION.to_owned()),
        (
            "anthropic-beta".to_owned(),
            FILES_API_BETA_HEADER.to_owned(),
        ),
    ]
}

struct HttpOutcome {
    status: u16,
    bytes: Vec<u8>,
}

/// The blocking reqwest request used by this crate's HTTP ports (`api.rs`,
/// `bridge_api.rs`). Transport and body-read failures are surfaced as strings
/// so they can become retriable outcomes, exactly like axios errors.
fn http_get(
    url: &str,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<HttpOutcome, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|error| error.to_string())?;
    let mut request = client.get(url);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request.send().map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .map_err(|error| error.to_string())?
        .to_vec();
    Ok(HttpOutcome { status, bytes })
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn http_post(
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    timeout: Duration,
) -> Result<HttpOutcome, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|error| error.to_string())?;
    let mut request = client.post(url).body(body);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request.send().map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .map_err(|error| error.to_string())?
        .to_vec();
    Ok(HttpOutcome { status, bytes })
}

fn download_file_with_policy(
    file_id: &str,
    config: &FilesApiConfig,
    policy: &DownloadRetryPolicy,
) -> Result<Vec<u8>, FilesApiError> {
    let base_url = resolve_api_base_url(config.base_url.as_deref(), &get_default_api_base_url());
    let url = format!("{base_url}/v1/files/{file_id}/content");
    let headers = files_api_headers(&config.oauth_token);
    let operation = format!("Download file {file_id}");

    retry_with_backoff(&operation, policy, |_attempt| {
        match http_get(&url, &headers, DOWNLOAD_TIMEOUT) {
            Ok(outcome) if outcome.status == 200 => Ok(RetryOutcome::Done(outcome.bytes)),
            // Non-retriable errors — throw immediately (`filesApi.ts:161-170`).
            Ok(outcome) if outcome.status == 404 => {
                Err(FilesApiError::new(format!("File not found: {file_id}")))
            }
            Ok(outcome) if outcome.status == 401 => Err(FilesApiError::new(
                "Authentication failed: invalid or missing API key. Run 'codeness auth login' to authenticate, or set the ANTHROPIC_API_KEY environment variable.",
            )),
            Ok(outcome) if outcome.status == 403 => Err(FilesApiError::new(format!(
                "Access denied to file: {file_id}"
            ))),
            // `validateStatus: status < 500` (`filesApi.ts:153`) makes axios
            // reject 5xx with its own message; 4xx below 500 resolves and takes
            // the `status ${status}` branch (`filesApi.ts:172`).
            Ok(outcome) if outcome.status >= 500 => Ok(RetryOutcome::Retry(Some(format!(
                "server error (HTTP {}): the API is temporarily unavailable",
                outcome.status
            )))),
            Ok(outcome) => Ok(RetryOutcome::Retry(Some(format!(
                "unexpected response (HTTP {})",
                outcome.status
            )))),
            Err(error) => Ok(RetryOutcome::Retry(Some(error))),
        }
    })
}

/// `downloadFile` (`filesApi.ts:132-180`).
pub fn download_file(file_id: &str, config: &FilesApiConfig) -> Result<Vec<u8>, FilesApiError> {
    download_file_with_policy(file_id, config, &DownloadRetryPolicy::default())
}

/// `randomUUID()` boundary for the multipart body (`filesApi.ts:425-426`):
/// `----FormBoundary<uuid>`. Node v4 UUID text uses `getrandom::fill` here,
/// the same seam `bridge_repl.rs` uses for its UUIDs.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn upload_boundary() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("getrandom");
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant 10xx
    format!(
        "----FormBoundary{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

/// Human-readable size in `fileSize > MAX_FILE_SIZE_BYTES` errors
/// (`filesApi.ts:420`): the byte counts are exact integers, never rounded.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn file_too_large_message(actual: usize) -> String {
    format!(
        "File exceeds maximum size of {} bytes (actual: {})",
        MAX_FILE_SIZE_BYTES, actual
    )
}

/// Basename following `path.basename(relativePath)` (`filesApi.ts:427`): the
/// trailing run after the last platform separator. `relativePath` uses `/`
/// in legacy specs on every platform, so split on both separators.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn basename(relative_path: &str) -> &str {
    relative_path
        .rsplit(|c: char| c == '/' || c == '\\')
        .next()
        .unwrap_or(relative_path)
}

/// Multipart body builder mirroring `filesApi.ts:425-455` byte-for-byte, so
/// the wire shape (part order, header order, CRLF placement) is pinned by
/// the loopback mock. Returns `(body, boundary)` for the Content-Type header.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn build_multipart_body(content: &[u8], relative_path: &str, boundary: &str) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    let filename = basename(relative_path);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nuser_data\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn upload_file_with_policy(
    file_path: &str,
    relative_path: &str,
    config: &FilesApiConfig,
    policy: &DownloadRetryPolicy,
) -> UploadResult {
    // Read outside the retry loop (`filesApi.ts:395-409`): not a network op.
    // A caller-supplied path that fails to read is a `file_read` failure
    // result, not a throw.
    let content = match std::fs::read(file_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return UploadResult::Failure {
                path: relative_path.to_owned(),
                error: error.to_string(),
            };
        }
    };
    let file_size = content.len();

    // Size check after the read, never before (`filesApi.ts:411-423`).
    if file_size as u64 > MAX_FILE_SIZE_BYTES {
        return UploadResult::Failure {
            path: relative_path.to_owned(),
            error: file_too_large_message(file_size),
        };
    }

    let boundary = upload_boundary();
    let body = build_multipart_body(&content, relative_path, &boundary);
    let base_url = resolve_api_base_url(config.base_url.as_deref(), &get_default_api_base_url());
    let url = format!("{base_url}/v1/files");
    let mut headers = files_api_headers(&config.oauth_token);
    headers.push((
        "Content-Type".to_owned(),
        format!("multipart/form-data; boundary={boundary}"),
    ));
    headers.push(("Content-Length".to_owned(), body.len().to_string()));
    let operation = format!("Upload file {relative_path}");
    // The retry closure borrows only `headers`/`url`/`body`; the success
    // value it builds must not capture `relative_path` by move, or the
    // post-retry path would read a partially moved binding (E0382).
    let rel_owned = relative_path.to_owned();
    let rel_for_success = rel_owned.clone();

    match retry_with_backoff(&operation, policy, |_attempt| {
        match http_post(&url, &headers, body.clone(), UPLOAD_TIMEOUT) {
            Ok(outcome) if outcome.status == 200 || outcome.status == 201 => {
                let file_id: Option<String> =
                    serde_json::from_slice::<serde_json::Value>(&outcome.bytes)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("id")
                                .and_then(|id| id.as_str())
                                .map(str::to_owned)
                        });
                match file_id {
                    Some(file_id) => Ok(RetryOutcome::Done(UploadResult::Success {
                        path: rel_for_success.clone(),
                        file_id,
                        size: file_size as u64,
                    })),
                    None => Ok(RetryOutcome::Retry(Some(
                        "Upload succeeded but no file ID returned".to_owned(),
                    ))),
                }
            }
            // Non-retriable — legacy throws `UploadNonRetriableError` and
            // returns a failure result without retrying.
            Ok(outcome) if outcome.status == 401 => Err(FilesApiError::new(
                "Authentication failed: invalid or missing API key. Run 'codeness auth login' to authenticate, or set the ANTHROPIC_API_KEY environment variable.",
            )),
            Ok(outcome) if outcome.status == 403 => {
                Err(FilesApiError::new("Access denied for upload"))
            }
            Ok(outcome) if outcome.status == 413 => {
                Err(FilesApiError::new("File too large for upload"))
            }
            Ok(outcome) if outcome.status >= 500 => Ok(RetryOutcome::Retry(Some(format!(
                "server error (HTTP {}): the API is temporarily unavailable",
                outcome.status
            )))),
            Ok(outcome) => Ok(RetryOutcome::Retry(Some(format!(
                "unexpected response (HTTP {})",
                outcome.status
            )))),
            Err(error) => Ok(RetryOutcome::Retry(Some(error))),
        }
    }) {
        Ok(result) => result,
        Err(error) => UploadResult::Failure {
            path: relative_path.to_owned(),
            error: error.message,
        },
    }
}

/// `uploadFile` (`filesApi.ts:378-552`, BYOC mode). Failures are returned as
/// `UploadResult::Failure`, never thrown; only a `getrandom` failure panics
/// on boundary generation, matching legacy `crypto.randomUUID()` always
/// succeeding.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn upload_file(file_path: &str, relative_path: &str, config: &FilesApiConfig) -> UploadResult {
    upload_file_with_policy(
        file_path,
        relative_path,
        config,
        &DownloadRetryPolicy::default(),
    )
}

/// `uploadSessionFiles` (`filesApi.ts:570-593`): parallel upload reusing the
/// `filesApi.ts:280-307` worker pool; results in input order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn upload_session_files(
    files: &[UploadSpec],
    config: &FilesApiConfig,
    concurrency: usize,
) -> Vec<UploadResult> {
    if files.is_empty() {
        return Vec::new();
    }

    let worker_count = concurrency.max(1).min(files.len());
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<UploadResult>>> = Mutex::new(vec![None; files.len()]);

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    if index >= files.len() {
                        break;
                    }
                    let spec = &files[index];
                    let result = upload_file(&spec.path, &spec.relative_path, config);
                    results
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())[index] = Some(result);
                }
            });
        }
    });

    results
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|result| result.expect("every scheduled file has a result"))
        .collect()
}

fn is_separator(character: char) -> bool {
    character == '/' || (cfg!(windows) && character == '\\')
}

fn is_sep_byte(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

const SEP: char = std::path::MAIN_SEPARATOR;

fn split_root(input: &str) -> (String, &str) {
    let bytes = input.as_bytes();
    if bytes.len() >= 2 && is_sep_byte(bytes[0]) && is_sep_byte(bytes[1]) {
        let mut index = 2;
        while index < bytes.len() && !is_sep_byte(bytes[index]) {
            index += 1;
        }
        if index >= bytes.len() {
            return (format!("\\\\{}\\", &input[2..]), "");
        }
        let server_end = index;
        index += 1;
        while index < bytes.len() && !is_sep_byte(bytes[index]) {
            index += 1;
        }
        let share_end = index;
        let rest_start = if index < bytes.len() {
            index + 1
        } else {
            index
        };
        let root = format!(
            "\\\\{}\\{}\\",
            &input[2..server_end],
            &input[server_end + 1..share_end]
        );
        return (root, &input[rest_start..]);
    }
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let root = format!("{}:\\", &input[..1]);
        let rest_start = if bytes.len() >= 3 && is_sep_byte(bytes[2]) {
            3
        } else {
            2
        };
        return (root, &input[rest_start..]);
    }
    if !bytes.is_empty() && is_sep_byte(bytes[0]) {
        return ("\\".to_owned(), &input[1..]);
    }
    (String::new(), input)
}

/// Lexical `path.normalize` (`filesApi.ts:192`): collapse `.` / empty segments,
/// resolve `..` lexically, clamp `..` at a root, and use the platform separator.
pub fn normalize_path(input: &str) -> String {
    let (root, rest) = split_root(input);
    let mut segments: Vec<&str> = Vec::new();

    for segment in rest.split(is_separator) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            match segments.last() {
                Some(last) if *last != ".." => {
                    segments.pop();
                }
                _ => {
                    if root.is_empty() {
                        segments.push(segment);
                    }
                    // At a root, `..` is dropped (Node's normalize behaviour).
                }
            }
        } else {
            segments.push(segment);
        }
    }

    if segments.is_empty() {
        if root.is_empty() {
            ".".to_owned()
        } else {
            root
        }
    } else {
        let mut result = root;
        result.push_str(&segments.join(&SEP.to_string()));
        result
    }
}

/// `path.join`, whose later absolute segment does NOT reset the result (unlike
/// `path.resolve`). Concatenate then normalize.
fn join_paths(base: &str, extra: &str) -> String {
    let mut combined = String::from(base);
    if !combined.is_empty() && !combined.ends_with(is_separator) {
        combined.push(SEP);
    }
    combined.push_str(extra);
    normalize_path(&combined)
}

/// `buildDownloadPath` (`filesApi.ts:187-210`).
///
/// The guard is `normalized.startsWith('..')`, a raw prefix test: it rejects
/// `../x`, `sub/../../x`, and also names like `..foo`. Everything is then
/// joined under `{basePath}/{sessionId}/uploads/`.
pub fn build_download_path(
    base_path: &Path,
    session_id: &str,
    relative_path: &str,
) -> Option<PathBuf> {
    let normalized = normalize_path(relative_path);
    if normalized.starts_with("..") {
        return None;
    }

    let base = base_path.to_string_lossy();
    let uploads_base = join_paths(&join_paths(base.as_ref(), session_id), "uploads");
    let redundant_prefixes = [format!("{uploads_base}{SEP}"), format!("{SEP}uploads{SEP}")];
    let clean_path = redundant_prefixes
        .iter()
        .find(|prefix| normalized.starts_with(prefix.as_str()))
        .map(|prefix| &normalized[prefix.len()..])
        .unwrap_or(normalized.as_str());

    Some(PathBuf::from(join_paths(&uploads_base, clean_path)))
}

/// `downloadAndSaveFile` (`filesApi.ts:219-267`) with the cwd supplied rather
/// than read, so the caller's workspace is explicit.
pub fn download_and_save_file_with_base(
    attachment: &FileSpec,
    config: &FilesApiConfig,
    base_path: &Path,
) -> DownloadResult {
    let FileSpec {
        file_id,
        relative_path,
    } = attachment;

    let Some(full_path) = build_download_path(base_path, &config.session_id, relative_path) else {
        return DownloadResult {
            file_id: file_id.clone(),
            path: String::new(),
            success: false,
            error: Some(format!("Invalid file path: {relative_path}")),
            bytes_written: None,
        };
    };

    let path_string = full_path.display().to_string();

    match download_file(file_id, config) {
        Ok(content) => {
            let directory_error = full_path
                .parent()
                .map(std::fs::create_dir_all)
                .and_then(|result| result.err());
            if let Some(error) = directory_error {
                return DownloadResult {
                    file_id: file_id.clone(),
                    path: path_string,
                    success: false,
                    error: Some(error.to_string()),
                    bytes_written: None,
                };
            }

            match std::fs::write(&full_path, &content) {
                Ok(()) => DownloadResult {
                    file_id: file_id.clone(),
                    path: path_string,
                    success: true,
                    error: None,
                    bytes_written: Some(content.len() as u64),
                },
                Err(error) => DownloadResult {
                    file_id: file_id.clone(),
                    path: path_string,
                    success: false,
                    error: Some(error.to_string()),
                    bytes_written: None,
                },
            }
        }
        Err(error) => DownloadResult {
            file_id: file_id.clone(),
            path: path_string,
            success: false,
            error: Some(error.message),
            bytes_written: None,
        },
    }
}

/// `downloadAndSaveFile`'s production entry: legacy uses `getCwd()`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn download_and_save_file(attachment: &FileSpec, config: &FilesApiConfig) -> DownloadResult {
    let base_path = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    download_and_save_file_with_base(attachment, config, &base_path)
}

/// `parallelWithLimit` (`filesApi.ts:280-307`): fixed worker count, results in
/// input order. The legacy `Math.min(concurrency, items.length)` is preserved,
/// with a floor of one worker so a bad concurrency cannot silently skip files.
pub fn download_session_files_with_base(
    files: &[FileSpec],
    config: &FilesApiConfig,
    base_path: &Path,
    concurrency: usize,
) -> Vec<DownloadResult> {
    if files.is_empty() {
        return Vec::new();
    }

    let worker_count = concurrency.max(1).min(files.len());
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<DownloadResult>>> = Mutex::new(vec![None; files.len()]);

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    if index >= files.len() {
                        break;
                    }
                    let result = download_and_save_file_with_base(&files[index], config, base_path);
                    results
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())[index] = Some(result);
                }
            });
        }
    });

    results
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|result| result.expect("every scheduled file has a result"))
        .collect()
}

/// `downloadSessionFiles` (`filesApi.ts:317-345`).
pub fn download_session_files(files: &[FileSpec], config: &FilesApiConfig) -> Vec<DownloadResult> {
    let base_path = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    download_session_files_with_base(files, config, &base_path, DEFAULT_CONCURRENCY)
}

/// `parseFileSpecs` (`filesApi.ts:722-748`).
///
/// Each argv element is additionally split on literal spaces (a sandbox gateway
/// may pass several specs in one string), empty fragments are dropped, and a
/// spec is `file_id:relative_path` on the first colon. Missing colon, empty id,
/// or empty path are skipped.
pub fn parse_file_specs(file_specs: &[String]) -> Vec<FileSpec> {
    parse_file_specs_logging(file_specs, &mut |_| {})
}

/// [`parse_file_specs`] with legacy's `logDebugError` line surfaced.
pub fn parse_file_specs_logging(
    file_specs: &[String],
    on_debug: &mut dyn FnMut(&str),
) -> Vec<FileSpec> {
    let mut files = Vec::new();

    let expanded_specs = file_specs
        .iter()
        .flat_map(|spec| spec.split(' '))
        .filter(|fragment| !fragment.is_empty());

    for spec in expanded_specs {
        let Some(colon_index) = spec.find(':') else {
            continue;
        };

        let file_id = &spec[..colon_index];
        let relative_path = &spec[colon_index + 1..];

        if file_id.is_empty() || relative_path.is_empty() {
            on_debug(&format!(
                "Invalid file spec: {spec}. Both file_id and path are required"
            ));
            continue;
        }

        files.push(FileSpec {
            file_id: file_id.to_owned(),
            relative_path: relative_path.to_owned(),
        });
    }

    files
}

/// Inputs `main.tsx:1311-1335` reads from parsed options and the environment.
pub struct FileDownloadInput<'a> {
    /// `options.file` (`main.tsx:1311-1313`).
    pub file: Option<&'a [String]>,
    /// `getSessionIngressAuthToken()` — `CLAUDE_CODE_SESSION_ACCESS_TOKEN`.
    pub session_access_token: Option<&'a str>,
    /// `process.env.CLAUDE_CODE_REMOTE_SESSION_ID`.
    pub remote_session_id: Option<&'a str>,
    /// `getSessionId()`.
    pub session_id: &'a str,
    /// `process.env.ANTHROPIC_BASE_URL`.
    pub anthropic_base_url: Option<&'a str>,
    /// `getOauthConfig().BASE_API_URL`.
    pub oauth_base_api_url: &'a str,
}

/// Result of the startup decision. Legacy side effects map to:
/// `Skipped`/`NoValidSpecs` → nothing to do, `ExitWithError` → write the
/// message to stderr and `process.exit(1)`, `Start` → keep the download
/// results for the pre-REPL await.
#[derive(Debug)]
pub enum FileDownloadPlan {
    /// No `--file` flag, or an empty list.
    Skipped,
    /// `main.tsx:1317-1320`.
    ExitWithError {
        message: &'static str,
        exit_code: i32,
    },
    /// Specs were supplied but none parsed; legacy starts no promise.
    NoValidSpecs,
    /// `main.tsx:1335`: `downloadSessionFiles(files, config)`.
    Start {
        files: Vec<FileSpec>,
        config: FilesApiConfig,
    },
}

/// The `--file` startup block (`main.tsx:1311-1335`).
///
/// Order is load-bearing: the ingress-token check runs before session-id
/// resolution and before parsing, so invalid specs with no token still exit.
pub fn plan_file_download(input: &FileDownloadInput<'_>) -> FileDownloadPlan {
    let Some(file_specs) = input.file else {
        return FileDownloadPlan::Skipped;
    };
    if file_specs.is_empty() {
        return FileDownloadPlan::Skipped;
    }

    let Some(session_token) = input.session_access_token.filter(|token| !token.is_empty()) else {
        return FileDownloadPlan::ExitWithError {
            message: SESSION_TOKEN_REQUIRED_MESSAGE,
            exit_code: EXIT_CODE_FAILURE,
        };
    };

    // `process.env.CLAUDE_CODE_REMOTE_SESSION_ID || getSessionId()`
    let file_session_id = input
        .remote_session_id
        .filter(|session| !session.is_empty())
        .unwrap_or(input.session_id);

    let files = parse_file_specs(file_specs);
    if files.is_empty() {
        return FileDownloadPlan::NoValidSpecs;
    }

    // `process.env.ANTHROPIC_BASE_URL || getOauthConfig().BASE_API_URL`
    let base_url = input
        .anthropic_base_url
        .filter(|url| !url.is_empty())
        .unwrap_or(input.oauth_base_api_url);

    FileDownloadPlan::Start {
        files,
        config: FilesApiConfig {
            oauth_token: session_token.to_owned(),
            base_url: Some(base_url.to_owned()),
            session_id: file_session_id.to_owned(),
        },
    }
}

/// The post-download warning at `main.tsx:3714-3720`.
pub fn download_failure_warning(results: &[DownloadResult]) -> Option<String> {
    let failed_count = results.iter().filter(|result| !result.success).count();
    (failed_count > 0).then(|| {
        format!(
            "Warning: {failed_count}/{} file(s) failed to download.",
            results.len()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    // -----------------------------------------------------------------------
    // Loopback mock server (same shape as `rust/bridge_api/tests.rs`)
    // -----------------------------------------------------------------------

    #[derive(Clone)]
    struct MockResponse {
        status: u16,
        body: Vec<u8>,
        delay: Duration,
    }

    impl MockResponse {
        fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
            Self {
                status,
                body: body.into(),
                delay: Duration::ZERO,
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
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock server");
            listener
                .set_nonblocking(true)
                .expect("mock listener is non-blocking");
            let address = listener.local_addr().expect("mock server address");
            let requests = Arc::new(Mutex::new(Vec::new()));
            let shutdown = Arc::new(AtomicBool::new(false));
            let collected = Arc::clone(&requests);
            let stop = Arc::clone(&shutdown);
            let handle = thread::spawn(move || {
                let mut index = 0;
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            socket
                                .set_nonblocking(false)
                                .expect("mock socket is blocking");
                            socket
                                .set_read_timeout(Some(Duration::from_secs(5)))
                                .expect("mock socket read timeout");
                            let Some(request) = read_http_request(&mut socket) else {
                                continue;
                            };
                            collected.lock().unwrap().push(request);
                            let response = responses.get(index).cloned().unwrap_or_else(|| {
                                MockResponse::new(500, b"unexpected request".to_vec())
                            });
                            index += 1;
                            if !sleep_with_shutdown(response.delay, &stop) {
                                break;
                            }
                            let _ = write_http_response(&mut socket, &response);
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

    fn sleep_with_shutdown(duration: Duration, stop: &AtomicBool) -> bool {
        let started = Instant::now();
        while started.elapsed() < duration {
            if stop.load(Ordering::SeqCst) {
                return false;
            }
            thread::sleep(Duration::from_millis(2));
        }
        !stop.load(Ordering::SeqCst)
    }

    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    fn read_http_request(socket: &mut TcpStream) -> Option<RecordedRequest> {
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

    fn write_http_response(socket: &mut TcpStream, response: &MockResponse) -> std::io::Result<()> {
        let reason = match response.status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            500 => "Internal Server Error",
            _ => "Status",
        };
        let head = format!(
            "HTTP/1.1 {} {}\r\ncontent-type: application/octet-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            response.status,
            reason,
            response.body.len()
        );
        socket.write_all(head.as_bytes())?;
        socket.write_all(&response.body)?;
        socket.flush()
    }

    // -----------------------------------------------------------------------
    // Test fixtures
    // -----------------------------------------------------------------------

    fn spec(file_id: &str, relative_path: &str) -> FileSpec {
        FileSpec {
            file_id: file_id.to_owned(),
            relative_path: relative_path.to_owned(),
        }
    }

    fn config(server: &MockServer) -> FilesApiConfig {
        FilesApiConfig {
            oauth_token: "session-token-abc".to_owned(),
            base_url: Some(server.base_url.clone()),
            session_id: "sess-1".to_owned(),
        }
    }

    fn test_dir(name: &str) -> PathBuf {
        let root = std::env::var_os("CODENESS_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("codeness-tests"));
        let path = root.join("files_api_test").join(name);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create external test directory");
        path
    }

    fn fast_policy() -> DownloadRetryPolicy {
        DownloadRetryPolicy {
            max_retries: MAX_RETRIES,
            base_delay: Duration::ZERO,
        }
    }

    fn to_vec(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    // -----------------------------------------------------------------------
    // parseFileSpecs
    // -----------------------------------------------------------------------

    #[test]
    fn parse_file_specs_splits_on_the_first_colon() {
        let files = parse_file_specs(&to_vec(&["file_1:dir/a.txt"]));
        assert_eq!(files, vec![spec("file_1", "dir/a.txt")]);
    }

    #[test]
    fn parse_file_specs_keeps_later_colons_in_the_path() {
        let files = parse_file_specs(&to_vec(&["file_1:a:b:c"]));
        assert_eq!(files, vec![spec("file_1", "a:b:c")]);
    }

    #[test]
    fn parse_file_specs_expands_space_separated_specs() {
        let files = parse_file_specs(&to_vec(&["file_1:a.txt file_2:b.txt"]));
        assert_eq!(
            files,
            vec![spec("file_1", "a.txt"), spec("file_2", "b.txt")]
        );
    }

    #[test]
    fn parse_file_specs_skips_specs_without_a_colon() {
        let files = parse_file_specs(&to_vec(&["nope", "file_1:a.txt"]));
        assert_eq!(files, vec![spec("file_1", "a.txt")]);
    }

    #[test]
    fn parse_file_specs_skips_an_empty_file_id() {
        assert!(parse_file_specs(&to_vec(&[":a.txt"])).is_empty());
    }

    #[test]
    fn parse_file_specs_skips_an_empty_relative_path() {
        assert!(parse_file_specs(&to_vec(&["file_1:"])).is_empty());
    }

    #[test]
    fn parse_file_specs_preserves_order_and_duplicates() {
        let files = parse_file_specs(&to_vec(&["b:1", "a:2", "b:1"]));
        assert_eq!(files, vec![spec("b", "1"), spec("a", "2"), spec("b", "1")]);
    }

    #[test]
    fn parse_file_specs_empty_input_yields_nothing() {
        assert!(parse_file_specs(&[]).is_empty());
        assert!(parse_file_specs(&to_vec(&["", "   "])).is_empty());
    }

    #[test]
    fn parse_file_specs_only_splits_literal_spaces() {
        // A tab is not `' '`, so it stays part of the path. Repeated spaces are
        // separate fragments (the empty one is filtered), so a stray `b.txt`
        // without a colon is skipped.
        let tabs = parse_file_specs(&to_vec(&["file_1:a\tb.txt"]));
        assert_eq!(tabs, vec![spec("file_1", "a\tb.txt")]);

        let repeated = parse_file_specs(&to_vec(&["file_1:a.txt  b.txt"]));
        assert_eq!(repeated, vec![spec("file_1", "a.txt")]);
    }

    #[test]
    fn parse_file_specs_logs_the_legacy_invalid_spec_message() {
        let mut messages = Vec::new();
        let files = parse_file_specs_logging(&to_vec(&[":a.txt", "file_1:"]), &mut |message| {
            messages.push(message.to_owned())
        });
        assert!(files.is_empty());
        assert_eq!(
            messages,
            vec![
                "Invalid file spec: :a.txt. Both file_id and path are required",
                "Invalid file spec: file_1:. Both file_id and path are required",
            ]
        );
    }

    // -----------------------------------------------------------------------
    // Base URL and headers
    // -----------------------------------------------------------------------

    #[test]
    fn default_api_base_url_prefers_anthropic_then_code_api_then_public() {
        assert_eq!(
            default_api_base_url(Some("https://a.example"), Some("https://b.example")),
            "https://a.example"
        );
        assert_eq!(
            default_api_base_url(None, Some("https://b.example")),
            "https://b.example"
        );
        assert_eq!(
            default_api_base_url(Some(""), Some("https://b.example")),
            "https://b.example"
        );
        assert_eq!(default_api_base_url(None, None), DEFAULT_API_BASE_URL);
    }

    #[test]
    fn resolve_api_base_url_treats_an_empty_config_base_as_absent() {
        assert_eq!(
            resolve_api_base_url(Some("https://x"), "https://d"),
            "https://x"
        );
        assert_eq!(resolve_api_base_url(None, "https://d"), "https://d");
        assert_eq!(resolve_api_base_url(Some(""), "https://d"), "https://d");
    }

    #[test]
    fn auth_headers_match_the_legacy_bytes_and_omit_x_api_key() {
        let server = MockServer::new(vec![MockResponse::new(200, b"abc".to_vec())]);
        let result = download_file("file_1", &config(&server)).unwrap();
        assert_eq!(result, b"abc");

        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/v1/files/file_1/content");
        assert_eq!(
            request.header("authorization"),
            Some("Bearer session-token-abc")
        );
        assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
        assert_eq!(
            request.header("anthropic-beta"),
            Some("files-api-2025-04-14,oauth-2025-04-20")
        );
        assert_eq!(
            request.header("x-api-key"),
            None,
            "OAuth Bearer replaces x-api-key"
        );
    }

    // -----------------------------------------------------------------------
    // Status handling and retry counts
    // -----------------------------------------------------------------------

    #[test]
    fn status_401_is_non_retriable_and_returns_the_legacy_message() {
        let server = MockServer::new(vec![MockResponse::new(401, b"no".to_vec())]);
        let error = download_file("file_1", &config(&server)).unwrap_err();
        assert_eq!(
            error.message,
            "Authentication failed: invalid or missing API key. Run 'codeness auth login' to authenticate, or set the ANTHROPIC_API_KEY environment variable."
        );
        assert_eq!(server.request_count(), 1, "401 must not be retried");
    }

    #[test]
    fn status_403_is_non_retriable() {
        let server = MockServer::new(vec![MockResponse::new(403, b"no".to_vec())]);
        let error = download_file("file_9", &config(&server)).unwrap_err();
        assert_eq!(error.message, "Access denied to file: file_9");
        assert_eq!(server.request_count(), 1);
    }

    #[test]
    fn status_404_is_non_retriable() {
        let server = MockServer::new(vec![MockResponse::new(404, b"no".to_vec())]);
        let error = download_file("file_9", &config(&server)).unwrap_err();
        assert_eq!(error.message, "File not found: file_9");
        assert_eq!(server.request_count(), 1);
    }

    #[test]
    fn status_500_retries_three_times_with_the_axios_message() {
        let server = MockServer::new(vec![
            MockResponse::new(500, b"e".to_vec()),
            MockResponse::new(500, b"e".to_vec()),
            MockResponse::new(500, b"e".to_vec()),
        ]);
        let error =
            download_file_with_policy("file_1", &config(&server), &fast_policy()).unwrap_err();
        assert_eq!(
            error.message,
            "Download file file_1 failed: server error (HTTP 500): the API is temporarily unavailable (after 3 attempts; check your network connection and API base URL, or run 'codeness auth status' to verify credentials)"
        );
        assert_eq!(server.request_count(), 3);
    }

    #[test]
    fn status_400_is_retriable_with_the_status_message() {
        let server = MockServer::new(vec![
            MockResponse::new(400, b"e".to_vec()),
            MockResponse::new(400, b"e".to_vec()),
            MockResponse::new(400, b"e".to_vec()),
        ]);
        let error =
            download_file_with_policy("file_1", &config(&server), &fast_policy()).unwrap_err();
        assert_eq!(
            error.message,
            "Download file file_1 failed: unexpected response (HTTP 400) (after 3 attempts; check your network connection and API base URL, or run 'codeness auth status' to verify credentials)"
        );
        assert_eq!(server.request_count(), 3);
    }

    #[test]
    fn retry_succeeds_on_the_second_attempt() {
        let server = MockServer::new(vec![
            MockResponse::new(500, b"e".to_vec()),
            MockResponse::new(200, b"payload".to_vec()),
        ]);
        let body = download_file_with_policy("file_1", &config(&server), &fast_policy()).unwrap();
        assert_eq!(body, b"payload");
        assert_eq!(server.request_count(), 2);
    }

    #[test]
    fn retry_succeeds_on_the_third_attempt() {
        let server = MockServer::new(vec![
            MockResponse::new(500, b"e".to_vec()),
            MockResponse::new(500, b"e".to_vec()),
            MockResponse::new(200, b"payload".to_vec()),
        ]);
        let body = download_file_with_policy("file_1", &config(&server), &fast_policy()).unwrap();
        assert_eq!(body, b"payload");
        assert_eq!(server.request_count(), 3);
    }

    #[test]
    fn retry_delay_schedule_is_500_then_1000_ms() {
        let policy = DownloadRetryPolicy::default();
        assert_eq!(policy.delay(1), Duration::from_millis(500));
        assert_eq!(policy.delay(2), Duration::from_millis(1000));
        assert_eq!(policy.delay(3), Duration::from_millis(2000));
    }

    #[test]
    fn retry_with_backoff_sleeps_the_scheduled_delays_and_throws_after_three() {
        let policy = DownloadRetryPolicy::default();
        let sleeps: Mutex<Vec<Duration>> = Mutex::new(Vec::new());
        let mut attempts = 0;
        let result: Result<(), FilesApiError> = retry_with_backoff_with(
            "Download file file_1",
            &policy,
            &|duration| sleeps.lock().unwrap().push(duration),
            |attempt| {
                attempts += 1;
                let _ = attempt;
                Ok(RetryOutcome::Retry(None))
            },
        );
        assert_eq!(
            result.unwrap_err().message,
            "Download file file_1 failed: the request did not succeed (after 3 attempts; check your network connection and API base URL, or run 'codeness auth status' to verify credentials)"
        );
        assert_eq!(attempts, 3);
        assert_eq!(
            *sleeps.lock().unwrap(),
            vec![Duration::from_millis(500), Duration::from_millis(1000)]
        );
    }

    #[test]
    fn retry_with_backoff_lets_non_retriable_errors_escape_immediately() {
        let policy = DownloadRetryPolicy::default();
        let sleeps: Mutex<Vec<Duration>> = Mutex::new(Vec::new());
        let mut attempts = 0;
        let result: Result<(), FilesApiError> = retry_with_backoff_with(
            "Download file file_1",
            &policy,
            &|duration| sleeps.lock().unwrap().push(duration),
            |_| {
                attempts += 1;
                Err(FilesApiError::new("fatal"))
            },
        );
        assert_eq!(result.unwrap_err().message, "fatal");
        assert_eq!(attempts, 1);
        assert!(sleeps.lock().unwrap().is_empty());
    }

    // -----------------------------------------------------------------------
    // Path resolution
    // -----------------------------------------------------------------------

    #[test]
    fn build_download_path_rejects_parent_traversal() {
        let base = Path::new("workspace");
        assert_eq!(build_download_path(base, "sess-1", "../secret.txt"), None);
        assert_eq!(
            build_download_path(base, "sess-1", "nested/../../secret.txt"),
            None
        );
        assert_eq!(build_download_path(base, "sess-1", ".."), None);
    }

    #[test]
    fn build_download_path_rejects_the_dotdot_prefix_even_for_ordinary_names() {
        // Legacy uses `startsWith('..')`, not a component check.
        assert_eq!(
            build_download_path(Path::new("workspace"), "s", "..foo"),
            None
        );
    }

    #[test]
    fn build_download_path_allows_internal_dotdot_that_stays_inside() {
        let base = Path::new("workspace");
        let expected = base.join("sess-1").join("uploads").join("x.txt");
        assert_eq!(
            build_download_path(base, "sess-1", "nested/../x.txt"),
            Some(expected)
        );
    }

    #[test]
    fn build_download_path_places_files_under_the_session_uploads_directory() {
        let base = test_dir("path_session_destdir");
        let expected = base.join("sess-A").join("uploads").join("a").join("b.txt");
        assert_eq!(
            build_download_path(&base, "sess-A", "a/b.txt"),
            Some(expected)
        );

        // The session id is the middle path component: same base and relative
        // path under different sessions must not collide.
        let other = base.join("sess-B").join("uploads").join("a").join("b.txt");
        assert_eq!(build_download_path(&base, "sess-B", "a/b.txt"), Some(other));
    }

    #[test]
    fn build_download_path_strips_a_redundant_absolute_uploads_prefix() {
        let base = test_dir("path_redundant_absolute");
        let relative = format!("{}/sess-1/uploads/existing.txt", base.display());
        let expected = base.join("sess-1").join("uploads").join("existing.txt");
        assert_eq!(
            build_download_path(&base, "sess-1", &relative),
            Some(expected)
        );
    }

    #[test]
    fn build_download_path_strips_a_leading_separator_uploads_prefix() {
        let base = test_dir("path_redundant_leading");
        let expected = base.join("sess-1").join("uploads").join("existing.txt");
        assert_eq!(
            build_download_path(&base, "sess-1", "/uploads/existing.txt"),
            Some(expected)
        );
    }

    #[test]
    fn build_download_path_does_not_strip_a_bare_uploads_directory() {
        // No leading separator, so `{sep}uploads{sep}` does not match and the
        // legacy result nests a second `uploads` directory.
        let base = test_dir("path_bare_uploads");
        let expected = base
            .join("sess-1")
            .join("uploads")
            .join("uploads")
            .join("existing.txt");
        assert_eq!(
            build_download_path(&base, "sess-1", "uploads/existing.txt"),
            Some(expected)
        );
    }

    #[test]
    fn normalize_path_matches_node_lexical_semantics() {
        assert_eq!(normalize_path("a/./b//c/"), format!("a{SEP}b{SEP}c"));
        assert_eq!(normalize_path("a/b/../c"), format!("a{SEP}c"));
        assert_eq!(normalize_path("a/b/../../c"), "c");
        assert_eq!(normalize_path("../../c"), format!("..{SEP}..{SEP}c"));
        assert_eq!(normalize_path(""), ".");
        assert_eq!(normalize_path("."), ".");
    }

    // -----------------------------------------------------------------------
    // Download-and-save behaviour
    // -----------------------------------------------------------------------

    #[test]
    fn download_and_save_writes_the_file_and_reports_bytes() {
        let server = MockServer::new(vec![MockResponse::new(200, b"hello world".to_vec())]);
        let base = test_dir("save_success");
        let result = download_and_save_file_with_base(
            &spec("file_1", "notes/a.txt"),
            &config(&server),
            &base,
        );

        assert!(result.success, "{result:?}");
        assert_eq!(result.file_id, "file_1");
        assert_eq!(result.bytes_written, Some(11));
        assert_eq!(result.error, None);
        let written = std::fs::read(
            base.join("sess-1")
                .join("uploads")
                .join("notes")
                .join("a.txt"),
        )
        .expect("downloaded file exists");
        assert_eq!(written, b"hello world");
    }

    #[test]
    fn download_and_save_creates_nested_parent_directories() {
        let server = MockServer::new(vec![MockResponse::new(200, b"deep".to_vec())]);
        let base = test_dir("save_nested");
        let result = download_and_save_file_with_base(
            &spec("file_1", "a/b/c/d.txt"),
            &config(&server),
            &base,
        );
        assert!(result.success, "{result:?}");
        assert!(
            base.join("sess-1")
                .join("uploads")
                .join("a")
                .join("b")
                .join("c")
                .join("d.txt")
                .exists()
        );
    }

    #[test]
    fn download_and_save_overwrites_a_partial_file_instead_of_resuming() {
        // Legacy has no resume path: `fs.writeFile` replaces the destination.
        let server = MockServer::new(vec![MockResponse::new(200, b"fresh".to_vec())]);
        let base = test_dir("save_partial_overwrite");
        let destination = base.join("sess-1").join("uploads").join("a.txt");
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        std::fs::write(&destination, b"stale-and-longer").unwrap();

        let result =
            download_and_save_file_with_base(&spec("file_1", "a.txt"), &config(&server), &base);
        assert!(result.success, "{result:?}");
        assert_eq!(result.bytes_written, Some(5));
        assert_eq!(std::fs::read(&destination).unwrap(), b"fresh");
    }

    #[test]
    fn download_and_save_reports_the_invalid_path_result_without_network() {
        let server = MockServer::new(vec![]);
        let base = test_dir("save_invalid");
        let result = download_and_save_file_with_base(
            &spec("file_1", "../escape.txt"),
            &config(&server),
            &base,
        );
        assert!(!result.success);
        assert_eq!(result.path, "");
        assert_eq!(
            result.error.as_deref(),
            Some("Invalid file path: ../escape.txt")
        );
        assert_eq!(result.bytes_written, None);
        assert_eq!(server.request_count(), 0);
    }

    #[test]
    fn download_and_save_reports_http_errors_on_the_result() {
        let server = MockServer::new(vec![MockResponse::new(404, b"no".to_vec())]);
        let base = test_dir("save_http_error");
        let result =
            download_and_save_file_with_base(&spec("file_7", "a.txt"), &config(&server), &base);
        assert!(!result.success);
        assert_eq!(result.error.as_deref(), Some("File not found: file_7"));
        assert_eq!(result.bytes_written, None);
        let expected_path = base.join("sess-1").join("uploads").join("a.txt");
        assert_eq!(Path::new(&result.path), expected_path);
        assert!(!expected_path.exists());
    }

    // -----------------------------------------------------------------------
    // Session-level downloads
    // -----------------------------------------------------------------------

    #[test]
    fn download_session_files_returns_empty_without_requests_for_no_files() {
        let server = MockServer::new(vec![]);
        let base = test_dir("session_empty");
        let results =
            download_session_files_with_base(&[], &config(&server), &base, DEFAULT_CONCURRENCY);
        assert!(results.is_empty());
        assert_eq!(server.request_count(), 0);
    }

    #[test]
    fn download_session_files_downloads_every_file_in_input_order() {
        // Identical bodies keep the assertions independent of which worker's
        // connection the mock accepts first.
        let server = MockServer::new(vec![
            MockResponse::new(200, b"payload".to_vec()),
            MockResponse::new(200, b"payload".to_vec()),
            MockResponse::new(200, b"payload".to_vec()),
        ]);
        let base = test_dir("session_parallel");
        let files = vec![
            spec("file_1", "one.txt"),
            spec("file_2", "two.txt"),
            spec("file_3", "three.txt"),
        ];
        let results =
            download_session_files_with_base(&files, &config(&server), &base, DEFAULT_CONCURRENCY);

        assert_eq!(results.len(), 3);
        assert_eq!(
            results
                .iter()
                .map(|result| result.file_id.as_str())
                .collect::<Vec<_>>(),
            vec!["file_1", "file_2", "file_3"]
        );
        assert!(results.iter().all(|result| result.success));
        assert_eq!(server.request_count(), 3);
        for name in ["one.txt", "two.txt", "three.txt"] {
            let path = base.join("sess-1").join("uploads").join(name);
            assert_eq!(std::fs::read(path).unwrap(), b"payload");
        }
    }

    #[test]
    fn download_constants_match_legacy() {
        assert_eq!(MAX_RETRIES, 3);
        assert_eq!(BASE_DELAY_MS, 500);
        assert_eq!(MAX_FILE_SIZE_BYTES, 500 * 1024 * 1024);
        assert_eq!(DEFAULT_CONCURRENCY, 5);
    }

    #[test]
    fn download_failure_warning_counts_failures() {
        let success = DownloadResult {
            file_id: "a".to_owned(),
            path: "a".to_owned(),
            success: true,
            error: None,
            bytes_written: Some(1),
        };
        let failure = DownloadResult {
            file_id: "b".to_owned(),
            path: "b".to_owned(),
            success: false,
            error: Some("boom".to_owned()),
            bytes_written: None,
        };
        assert_eq!(
            download_failure_warning(&[success.clone(), failure.clone(), failure]),
            Some("Warning: 2/3 file(s) failed to download.".to_owned())
        );
        assert_eq!(download_failure_warning(&[success]), None);
        assert_eq!(download_failure_warning(&[]), None);
    }

    // -----------------------------------------------------------------------
    // `--file` startup plan (`main.tsx:1311-1335`)
    // -----------------------------------------------------------------------

    fn input<'a>(file: Option<&'a [String]>) -> FileDownloadInput<'a> {
        FileDownloadInput {
            file,
            session_access_token: Some("ingress-token"),
            remote_session_id: None,
            session_id: "local-session",
            anthropic_base_url: Some("https://anthropic.example"),
            oauth_base_api_url: "https://oauth.example",
        }
    }

    #[test]
    fn plan_file_download_skips_without_the_flag_or_with_an_empty_list() {
        assert!(matches!(
            plan_file_download(&input(None)),
            FileDownloadPlan::Skipped
        ));
        let empty: Vec<String> = Vec::new();
        assert!(matches!(
            plan_file_download(&input(Some(&empty))),
            FileDownloadPlan::Skipped
        ));
    }

    #[test]
    fn plan_file_download_requires_the_session_ingress_token() {
        let specs = to_vec(&["file_1:a.txt"]);
        let mut missing = input(Some(&specs));
        missing.session_access_token = None;
        match plan_file_download(&missing) {
            FileDownloadPlan::ExitWithError { message, exit_code } => {
                assert_eq!(message, SESSION_TOKEN_REQUIRED_MESSAGE);
                assert_eq!(exit_code, 1);
            }
            other => panic!("expected an exit plan, got {other:?}"),
        }

        let mut empty = input(Some(&specs));
        empty.session_access_token = Some("");
        assert!(matches!(
            plan_file_download(&empty),
            FileDownloadPlan::ExitWithError { .. }
        ));
    }

    #[test]
    fn plan_file_download_checks_the_token_before_parsing_specs() {
        // Invalid specs must not turn a missing-token exit into a no-op.
        let specs = to_vec(&["not-a-spec"]);
        let mut invalid = input(Some(&specs));
        invalid.session_access_token = None;
        assert!(matches!(
            plan_file_download(&invalid),
            FileDownloadPlan::ExitWithError { .. }
        ));
    }

    #[test]
    fn plan_file_download_returns_no_valid_specs_when_every_spec_is_malformed() {
        let specs = to_vec(&["nope", "file_1:"]);
        assert!(matches!(
            plan_file_download(&input(Some(&specs))),
            FileDownloadPlan::NoValidSpecs
        ));
    }

    #[test]
    fn plan_file_download_prefers_the_remote_session_id() {
        let specs = to_vec(&["file_1:a.txt"]);
        let mut value = input(Some(&specs));
        value.remote_session_id = Some("remote-session");
        match plan_file_download(&value) {
            FileDownloadPlan::Start { files, config } => {
                assert_eq!(files, vec![spec("file_1", "a.txt")]);
                assert_eq!(config.session_id, "remote-session");
                assert_eq!(config.oauth_token, "ingress-token");
                assert_eq!(
                    config.base_url.as_deref(),
                    Some("https://anthropic.example")
                );
            }
            other => panic!("expected a start plan, got {other:?}"),
        }
    }

    #[test]
    fn plan_file_download_falls_back_to_the_local_session_id() {
        let specs = to_vec(&["file_1:a.txt"]);
        let mut value = input(Some(&specs));
        value.remote_session_id = Some("");
        match plan_file_download(&value) {
            FileDownloadPlan::Start { config, .. } => {
                assert_eq!(config.session_id, "local-session")
            }
            other => panic!("expected a start plan, got {other:?}"),
        }
    }

    #[test]
    fn plan_file_download_falls_back_to_the_oauth_base_url() {
        let specs = to_vec(&["file_1:a.txt"]);
        let mut value = input(Some(&specs));
        value.anthropic_base_url = None;
        match plan_file_download(&value) {
            FileDownloadPlan::Start { config, .. } => {
                assert_eq!(config.base_url.as_deref(), Some("https://oauth.example"))
            }
            other => panic!("expected a start plan, got {other:?}"),
        }

        let mut empty = input(Some(&specs));
        empty.anthropic_base_url = Some("");
        match plan_file_download(&empty) {
            FileDownloadPlan::Start { config, .. } => {
                assert_eq!(config.base_url.as_deref(), Some("https://oauth.example"))
            }
            other => panic!("expected a start plan, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Upload (`filesApi.ts:378-593`, BYOC mode)
    // -----------------------------------------------------------------------

    fn upload_config(server: &MockServer) -> FilesApiConfig {
        FilesApiConfig {
            oauth_token: "upload-token-xyz".to_owned(),
            base_url: Some(server.base_url.clone()),
            session_id: "sess-upload".to_owned(),
        }
    }

    fn write_upload_source(base: &Path, name: &str, bytes: &[u8]) -> String {
        std::fs::create_dir_all(base).expect("create upload source dir");
        let path = base.join(name);
        std::fs::write(&path, bytes).expect("write upload source file");
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn upload_file_posts_the_legacy_multipart_shape_and_parses_the_file_id() {
        let server = MockServer::new(vec![MockResponse::new(
            201,
            br#"{"id":"file_011CNha8iCJcU1wXNR6q4V8w","filename":"a.txt","size_bytes":11}"#
                .to_vec(),
        )]);
        let base = test_dir("upload_success");
        let source = write_upload_source(&base, "a.txt", b"hello world");

        let result = upload_file(&source, "notes/a.txt", &upload_config(&server));
        match result {
            UploadResult::Success {
                path,
                file_id,
                size,
            } => {
                assert_eq!(path, "notes/a.txt");
                assert_eq!(file_id, "file_011CNha8iCJcU1wXNR6q4V8w");
                assert_eq!(size, 11);
            }
            UploadResult::Failure { error, .. } => panic!("expected success, got failure: {error}"),
        }

        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/v1/files");
        assert_eq!(
            request.header("authorization"),
            Some("Bearer upload-token-xyz")
        );
        assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
        assert_eq!(
            request.header("anthropic-beta"),
            Some("files-api-2025-04-14,oauth-2025-04-20")
        );
        assert_eq!(request.header("x-api-key"), None);

        let content_type = request.header("content-type").expect("multipart header");
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .expect("multipart content type");
        assert!(
            boundary.starts_with("----FormBoundary"),
            "boundary: {boundary}"
        );
        let expected = build_multipart_body(b"hello world", "notes/a.txt", boundary);
        assert_eq!(request.body, expected);
        assert_eq!(
            request.header("content-length"),
            Some(expected.len().to_string()).as_deref()
        );
    }

    #[test]
    fn upload_file_accepts_a_200_response() {
        let server = MockServer::new(vec![MockResponse::new(
            200,
            br#"{"id":"file_200ok"}"#.to_vec(),
        )]);
        let base = test_dir("upload_200");
        let source = write_upload_source(&base, "b.txt", b"abc");
        let result = upload_file(&source, "b.txt", &upload_config(&server));
        assert!(
            matches!(result, UploadResult::Success { ref file_id, .. } if file_id == "file_200ok"),
            "{result:?}"
        );
        assert_eq!(server.request_count(), 1);
    }

    #[test]
    fn upload_file_retries_when_the_response_has_no_file_id() {
        let server = MockServer::new(vec![
            MockResponse::new(200, br#"{"name":"missing-id"}"#.to_vec()),
            MockResponse::new(200, br#"{"id":"file_second"}"#.to_vec()),
        ]);
        let base = test_dir("upload_no_id_retry");
        let source = write_upload_source(&base, "c.txt", b"xyz");
        let result =
            upload_file_with_policy(&source, "c.txt", &upload_config(&server), &fast_policy());
        assert!(
            matches!(result, UploadResult::Success { ref file_id, .. } if file_id == "file_second"),
            "{result:?}"
        );
        assert_eq!(server.request_count(), 2);
    }

    #[test]
    fn upload_file_no_id_after_all_retries_is_a_failure_result() {
        let server = MockServer::new(vec![
            MockResponse::new(200, br#"{}"#.to_vec()),
            MockResponse::new(200, br#"{}"#.to_vec()),
            MockResponse::new(200, br#"{}"#.to_vec()),
        ]);
        let base = test_dir("upload_no_id_exhausted");
        let source = write_upload_source(&base, "d.txt", b"xyz");
        let result =
            upload_file_with_policy(&source, "d.txt", &upload_config(&server), &fast_policy());
        match result {
            UploadResult::Failure { path, error } => {
                assert_eq!(path, "d.txt");
                assert_eq!(
                    error,
                    "Upload file d.txt failed: Upload succeeded but no file ID returned (after 3 attempts; check your network connection and API base URL, or run 'codeness auth status' to verify credentials)"
                );
            }
            other => panic!("expected failure, got {other:?}"),
        }
        assert_eq!(server.request_count(), 3);
    }

    #[test]
    fn upload_file_401_is_non_retriable_and_returns_the_legacy_message() {
        let server = MockServer::new(vec![MockResponse::new(401, b"no".to_vec())]);
        let base = test_dir("upload_401");
        let source = write_upload_source(&base, "e.txt", b"data");
        let result = upload_file(&source, "e.txt", &upload_config(&server));
        match result {
            UploadResult::Failure { error, .. } => {
                assert_eq!(
                    error,
                    "Authentication failed: invalid or missing API key. Run 'codeness auth login' to authenticate, or set the ANTHROPIC_API_KEY environment variable."
                )
            }
            other => panic!("expected failure, got {other:?}"),
        }
        assert_eq!(server.request_count(), 1, "401 must not be retried");
    }

    #[test]
    fn upload_file_403_is_non_retriable() {
        let server = MockServer::new(vec![MockResponse::new(403, b"no".to_vec())]);
        let base = test_dir("upload_403");
        let source = write_upload_source(&base, "f.txt", b"data");
        let result = upload_file(&source, "f.txt", &upload_config(&server));
        match result {
            UploadResult::Failure { error, .. } => assert_eq!(error, "Access denied for upload"),
            other => panic!("expected failure, got {other:?}"),
        }
        assert_eq!(server.request_count(), 1);
    }

    #[test]
    fn upload_file_413_is_non_retriable() {
        let server = MockServer::new(vec![MockResponse::new(413, b"big".to_vec())]);
        let base = test_dir("upload_413");
        let source = write_upload_source(&base, "g.txt", b"data");
        let result = upload_file(&source, "g.txt", &upload_config(&server));
        match result {
            UploadResult::Failure { error, .. } => {
                assert_eq!(error, "File too large for upload")
            }
            other => panic!("expected failure, got {other:?}"),
        }
        assert_eq!(server.request_count(), 1);
    }

    #[test]
    fn upload_file_500_retries_then_succeeds() {
        let server = MockServer::new(vec![
            MockResponse::new(500, b"e".to_vec()),
            MockResponse::new(200, br#"{"id":"file_after_500"}"#.to_vec()),
        ]);
        let base = test_dir("upload_500_retry");
        let source = write_upload_source(&base, "h.txt", b"data");
        let result =
            upload_file_with_policy(&source, "h.txt", &upload_config(&server), &fast_policy());
        assert!(
            matches!(result, UploadResult::Success { ref file_id, .. } if file_id == "file_after_500"),
            "{result:?}"
        );
        assert_eq!(server.request_count(), 2);
    }

    #[test]
    fn upload_file_500_after_three_attempts_is_a_failure_result() {
        let server = MockServer::new(vec![
            MockResponse::new(500, b"e".to_vec()),
            MockResponse::new(500, b"e".to_vec()),
            MockResponse::new(500, b"e".to_vec()),
        ]);
        let base = test_dir("upload_500_exhausted");
        let source = write_upload_source(&base, "i.txt", b"data");
        let result =
            upload_file_with_policy(&source, "i.txt", &upload_config(&server), &fast_policy());
        match result {
            UploadResult::Failure { error, .. } => {
                assert_eq!(
                    error,
                    "Upload file i.txt failed: server error (HTTP 500): the API is temporarily unavailable (after 3 attempts; check your network connection and API base URL, or run 'codeness auth status' to verify credentials)"
                )
            }
            other => panic!("expected failure, got {other:?}"),
        }
        assert_eq!(server.request_count(), 3);
    }

    #[test]
    fn upload_file_400_is_retriable_with_the_status_message() {
        let server = MockServer::new(vec![
            MockResponse::new(400, b"e".to_vec()),
            MockResponse::new(400, b"e".to_vec()),
            MockResponse::new(400, b"e".to_vec()),
        ]);
        let base = test_dir("upload_400");
        let source = write_upload_source(&base, "j.txt", b"data");
        let result =
            upload_file_with_policy(&source, "j.txt", &upload_config(&server), &fast_policy());
        match result {
            UploadResult::Failure { error, .. } => assert_eq!(
                error,
                "Upload file j.txt failed: unexpected response (HTTP 400) (after 3 attempts; check your network connection and API base URL, or run 'codeness auth status' to verify credentials)"
            ),
            other => panic!("expected failure, got {other:?}"),
        }
        assert_eq!(server.request_count(), 3);
    }

    #[test]
    fn upload_file_missing_source_returns_a_file_read_failure_without_network() {
        let server = MockServer::new(vec![]);
        let base = test_dir("upload_missing");
        let missing = base
            .join("does-not-exist.txt")
            .to_string_lossy()
            .into_owned();
        let result = upload_file(&missing, "ghost.txt", &upload_config(&server));
        match result {
            UploadResult::Failure { path, error } => {
                assert_eq!(path, "ghost.txt");
                assert!(!error.is_empty(), "read error must be surfaced");
            }
            other => panic!("expected failure, got {other:?}"),
        }
        assert_eq!(server.request_count(), 0);
    }

    #[test]
    fn upload_file_size_check_fires_after_a_successful_read() {
        // Sparse file one byte over the legacy 500MB cap: reading it must
        // succeed (lazy blocks) and the size failure must fire before any
        // multipart body is built or any request is sent.
        let server = MockServer::new(vec![]);
        let base = test_dir("upload_too_large");
        let path = base.join("huge.bin");
        let file = std::fs::File::create(&path).expect("create sparse file");
        file.set_len(MAX_FILE_SIZE_BYTES + 1)
            .expect("truncate to cap + 1");
        drop(file);
        let result = upload_file(&path.to_string_lossy(), "huge.bin", &upload_config(&server));
        match result {
            UploadResult::Failure { path, error } => {
                assert_eq!(path, "huge.bin");
                assert_eq!(
                    error,
                    format!(
                        "File exceeds maximum size of {} bytes (actual: {})",
                        MAX_FILE_SIZE_BYTES,
                        MAX_FILE_SIZE_BYTES + 1
                    )
                );
            }
            other => panic!("expected failure, got {other:?}"),
        }
        assert_eq!(server.request_count(), 0);
    }

    #[test]
    fn upload_multipart_body_matches_the_legacy_part_layout() {
        let body = build_multipart_body(b"BODY", "dir/name.bin", "BOUNDARY");
        let expected = b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; filename=\"name.bin\"\r\nContent-Type: application/octet-stream\r\n\r\nBODY\r\n--BOUNDARY\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nuser_data\r\n--BOUNDARY--\r\n";
        assert_eq!(body, expected);
    }

    #[test]
    fn upload_basename_matches_path_basename() {
        assert_eq!(basename("notes/a.txt"), "a.txt");
        assert_eq!(basename("a.txt"), "a.txt");
        assert_eq!(basename("dir/sub/name.bin"), "name.bin");
    }

    #[test]
    fn upload_session_files_returns_empty_without_requests_for_no_files() {
        let server = MockServer::new(vec![]);
        let results = upload_session_files(&[], &upload_config(&server), DEFAULT_CONCURRENCY);
        assert!(results.is_empty());
        assert_eq!(server.request_count(), 0);
    }

    #[test]
    fn upload_session_files_uploads_every_file_in_input_order() {
        let server = MockServer::new(vec![
            MockResponse::new(201, br#"{"id":"file_one"}"#.to_vec()),
            MockResponse::new(201, br#"{"id":"file_one"}"#.to_vec()),
            MockResponse::new(201, br#"{"id":"file_one"}"#.to_vec()),
        ]);
        let base = test_dir("upload_session_parallel");
        let files: Vec<UploadSpec> = ["one.txt", "two.txt", "three.txt"]
            .iter()
            .map(|name| UploadSpec {
                path: write_upload_source(&base, name, b"payload"),
                relative_path: name.to_string(),
            })
            .collect();

        let results = upload_session_files(&files, &upload_config(&server), DEFAULT_CONCURRENCY);
        assert_eq!(results.len(), 3);
        assert_eq!(
            results.iter().map(UploadResult::path).collect::<Vec<_>>(),
            vec!["one.txt", "two.txt", "three.txt"]
        );
        assert!(results.iter().all(UploadResult::is_success));
        assert_eq!(server.request_count(), 3);
        assert!(
            server
                .requests()
                .iter()
                .all(|request| request.method == "POST" && request.path == "/v1/files")
        );
    }
}
