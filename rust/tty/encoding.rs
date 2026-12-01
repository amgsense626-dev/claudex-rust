//! Windows console output without a console-codepage round trip.
//!
//! The live band cannot hold `io::stdout()`'s process-global reentrant lock:
//! the host keeps that lock for a whole rich turn.  `CONOUT$` gives the band an
//! independent handle to the same screen buffer, but `WriteFile` on that handle
//! interprets UTF-8 bytes in the console output codepage (936 on the measured
//! legacy/Rust machine). For example, U+2801 and U+2026 become mojibake with
//! replacement bytes; the finding recorded `e9 89 81 3f` and `e9 88 a5 3f`.
//! Writing UTF-16 with `WriteConsoleW`, as Node's TTY
//! path does, preserves those code points.
//!
//! Redirected output is different: it must remain the original UTF-8 bytes.
//! The owner falls back to `io::stdout()` when no real console handle exists.

/// Decode as much of `pending ++ buf` as possible into UTF-16 code units.
///
/// A split code point remains in `pending`. Invalid input is consumed lossily
/// once, so a bad byte cannot permanently stall subsequent terminal output.
pub(crate) fn take_utf16_chunk(pending: &mut Vec<u8>, buf: &[u8]) -> Vec<u16> {
    pending.extend_from_slice(buf);
    let valid = match std::str::from_utf8(pending) {
        Ok(text) => {
            let units = text.encode_utf16().collect();
            pending.clear();
            return units;
        }
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        Err(_) => pending.len(),
    };
    let tail = pending.split_off(valid);
    let units = String::from_utf8_lossy(pending).encode_utf16().collect();
    *pending = tail;
    units
}

#[cfg(windows)]
mod windows {
    use std::io::{self, Write};

    use super::take_utf16_chunk;

    #[link(name = "kernel32")]
    #[allow(clashing_extern_declarations)]
    unsafe extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut core::ffi::c_void,
            disposition: u32,
            flags: u32,
            template: *mut core::ffi::c_void,
        ) -> *mut core::ffi::c_void;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
        fn GetConsoleMode(handle: *mut core::ffi::c_void, mode: *mut u32) -> i32;
        fn WriteConsoleW(
            handle: *mut core::ffi::c_void,
            buffer: *const u16,
            len: u32,
            written: *mut u32,
            reserved: *mut core::ffi::c_void,
        ) -> i32;
    }

    /// An independently opened console screen buffer, written as UTF-16.
    pub(crate) struct ConsoleHandleWriter {
        handle: *mut core::ffi::c_void,
        pending: Vec<u8>,
    }

    // A Windows console handle is valid across threads. The tty owner protects
    // the writer with a mutex, so neither the handle nor pending is concurrent.
    unsafe impl Send for ConsoleHandleWriter {}

    impl Drop for ConsoleHandleWriter {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    impl ConsoleHandleWriter {
        pub(crate) fn open() -> Option<Self> {
            const GENERIC_READ: u32 = 0x8000_0000;
            const GENERIC_WRITE: u32 = 0x4000_0000;
            const FILE_SHARE_READ: u32 = 1;
            const FILE_SHARE_WRITE: u32 = 2;
            const OPEN_EXISTING: u32 = 3;
            let name: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null_mut(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if handle.is_null() || handle as isize == -1 {
                return None;
            }
            let mut mode = 0;
            if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
                unsafe {
                    CloseHandle(handle);
                }
                return None;
            }
            Some(Self {
                handle,
                pending: Vec::new(),
            })
        }
    }

    impl Write for ConsoleHandleWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let units = take_utf16_chunk(&mut self.pending, buf);
            let mut written_total = 0;
            while written_total < units.len() {
                let mut written = 0;
                let ok = unsafe {
                    WriteConsoleW(
                        self.handle,
                        units[written_total..].as_ptr(),
                        u32::try_from(units.len() - written_total).unwrap_or(u32::MAX),
                        &mut written,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                if written == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "WriteConsoleW wrote no UTF-16 code units",
                    ));
                }
                written_total += written as usize;
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(windows)]
pub(crate) use windows::ConsoleHandleWriter;

#[cfg(test)]
mod tests {
    use super::take_utf16_chunk;

    #[test]
    fn console_bytes_preserve_braille_ellipsis_cjk_and_non_bmp() {
        let mut pending = Vec::new();
        let text = "\u{2801}\u{2802} Forming\u{2026} 中文 \u{1f431}";
        let units = take_utf16_chunk(&mut pending, text.as_bytes());
        assert!(pending.is_empty());
        assert_eq!(String::from_utf16(&units).unwrap(), text);
        assert_eq!(units[..2], [0x2801, 0x2802]);
        assert!(units.contains(&0x2026));
        assert!(units.ends_with(&[0xd83d, 0xdc31]));

        // These are the exact UTF-8 sequences expected on a ConPTY wire after
        // WriteConsoleW, not the CP936 decode/re-encode result.
        let bytes = String::from_utf16(&units).unwrap().into_bytes();
        assert_eq!(bytes, text.as_bytes());
        for mangled in [
            b"\xe9\x89\x85\x3f".as_slice(), // U+2801 measured through WriteFile.
            b"\xe9\x89\x81\x3f".as_slice(), // U+2802 from the parity finding.
            b"\xe9\x88\xa5\x3f".as_slice(), // U+2026 through WriteFile.
        ] {
            assert!(!bytes.windows(4).any(|w| w == mangled));
        }
    }

    #[test]
    fn split_utf8_is_not_decoded_as_two_replacement_characters() {
        for text in ["\u{2801}", "\u{2026}", "中", "\u{1f431}"] {
            for split in 1..text.len() {
                let mut pending = Vec::new();
                let mut units = take_utf16_chunk(&mut pending, &text.as_bytes()[..split]);
                units.extend(take_utf16_chunk(&mut pending, &text.as_bytes()[split..]));
                assert!(pending.is_empty(), "leftover tail for {text:?} at {split}");
                assert_eq!(String::from_utf16(&units).unwrap(), text);
            }
        }
    }
}
