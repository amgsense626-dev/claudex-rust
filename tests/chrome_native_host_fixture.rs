//! `--chrome-native-host` must be the live entrypoint, not a stub.
//!
//! The pipe name derives from USER/USERNAME, so the fixture gives the child a
//! unique username: it can never collide with a real installed host or with a
//! parallel test. stdin is null, which is Chrome's clean EOF; the host must
//! bind, pump, stop, and exit 0.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn chrome_native_host_entrypoint_binds_and_exits_on_eof() {
    let unique = format!("codeness-test-{}", std::process::id());
    let mut child = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .arg("--chrome-native-host")
        .env("USER", &unique)
        .env("USERNAME", &unique)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn codeness --chrome-native-host");

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().expect("poll native-host child") {
            assert!(status.success(), "native host exited with {status}");
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("--chrome-native-host did not exit on stdin EOF within 30s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
