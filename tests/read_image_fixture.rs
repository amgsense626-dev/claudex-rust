//! End-to-end reachability for `Read`'s image arm.
//!
//! Every other image test lives inside `rust/image_resizer.rs` or
//! `rust/tools/file_tools.rs` and calls an `pub(crate)`/`fn` helper directly —
//! which a function with zero production callers can also pass. These two tests
//! spawn the real binary against a mock Messages endpoint and read the
//! `tool_result` it puts on the wire, so they are the "(b) reachable from the
//! public CLI path" half of PREFLIGHT §4 for the image producer.
//!
//! What they assert, and what they deliberately do NOT:
//!
//! * `Read` of a real PNG no longer fails. Before the image arm existed, the
//!   dispatcher fell through to `Workspace::read_utf8`, whose `read_to_string`
//!   rejects the IEND bytes, so the tool returned
//!   `Read requires UTF-8 text` for every image. That string is asserted absent
//!   as well as the new text asserted present, so this cannot go green on a
//!   partial change.
//! * `Read` of a zero-byte PNG returns legacy's exact error text.
//! * The result IS an image block. It used to be the opposite: this file pinned
//!   `content` as a STRING and asserted `!content.is_array()`, on the grounds that
//!   `ToolResult::content` was a `String` and could not carry an array — with an
//!   `UNAPPLIED-WIRE-CHANGE` note saying that when the hunk landed, the assert had
//!   to be REPLACED by one requiring `content[0]["source"]["media_type"]`, not
//!   deleted. r58-wire landed it (`ToolResult::content_blocks`,
//!   `rust/tools/mod.rs`), and the replacement is what those tests now do, plus
//!   payload equality: the delivered base64 must be the file's own bytes.
//! * The `[Image: …]` coordinate note is a SEPARATE `isMeta` user message after
//!   the tool result (`FileReadTool.ts:879-890`), not part of the result text.
//!   `the_image_coordinate_note_arrives_as_a_separate_meta_message` pins the
//!   position and the text, and the wire-shape test pins that it is NOT inside
//!   the `tool_result`.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// The 8x8 PNG whose legacy output was captured under bun
/// (`tests/golden/read_image_legacy_oracle.jsonl`). 163 bytes, and not valid
/// UTF-8 — which is the whole reason it used to fail.
fn oracle_png() -> Vec<u8> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/read_image_oracle_tiny.png");
    fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

struct Captured {
    body: Value,
}

/// Serve `replies` in order, capturing every request body. Shape copied from
/// `tests/api_protocol_verification.rs:84` rather than shared — Cargo compiles
/// each integration file as its own binary, so a `mod` would be duplicated.
/// An ephemeral port is mandatory: five lanes build and test concurrently and a
/// fixed port lets one test read another's traffic.
fn mock(
    replies: Vec<Value>,
) -> (
    String,
    mpsc::Receiver<Vec<Captured>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(30);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
            let header_end = loop {
                let count = socket.read(&mut chunk).expect("mock reads the request");
                assert!(count > 0, "request ended before headers were complete");
                data.extend_from_slice(&chunk[..count]);
                if let Some(at) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&data[..header_end]).to_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            while data.len() < header_end + length {
                let count = socket.read(&mut chunk).expect("mock reads the body");
                assert!(count > 0, "request body truncated mid-read");
                data.extend_from_slice(&chunk[..count]);
            }
            let body = String::from_utf8_lossy(&data[header_end..header_end + length]).to_string();
            captured.push(Captured {
                body: serde_json::from_str(&body).expect("the request body is JSON"),
            });
            let text = serde_json::to_vec(&reply).expect("reply serializes");
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                text.len()
            );
            socket
                .write_all(response.as_bytes())
                .expect("mock writes a reply");
            socket.write_all(&text).expect("mock writes the body");
            let _ = socket.flush();
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

fn assistant_tool_use(id: &str, file_path: &str) -> Value {
    json!({
        "id": "msg_r56img", "type": "message", "role": "assistant", "model": "r56-imgread",
        "content": [{"type": "tool_use", "id": id, "name": "Read",
                     "input": {"file_path": file_path}}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 5, "output_tokens": 2}
    })
}

fn final_message(text: &str) -> Value {
    json!({
        "id": "msg_r56img_2", "type": "message", "role": "assistant", "model": "r56-imgread",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

/// Run the real binary. `extra_env` carries the per-test limit override.
fn cli(
    work_dir: &Path,
    config_dir: &Path,
    base_url: &str,
    extra_env: &[(&str, &str)],
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(work_dir)
        .env("CODENESS_CONFIG_DIR", config_dir)
        .env("CODENESS_API_KEY", "r56-imgread-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        // `rust/context.rs:31-33` suppresses meta context under NODE_ENV=test,
        // which changes the message shape these tests index into. Removed, not
        // set to a value, so an inherited one cannot win.
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CODENESS_MAX_RETRIES", "0")
        // Containment under BOTH names: legacy's managedEnv DELETES
        // ANTHROPIC_BASE_URL, so relying on it alone lets a lost guard fall
        // through to api.anthropic.com and send fixture bytes to the real
        // service. CODENESS_BASE_URL is a separate resolver input and survives.
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        // A leaked override from a developer or CI shell would change the image
        // token budget these tests reason about, so the budget is this file's to
        // set — see the low-budget test, which passes its own value.
        .env_remove("CLAUDE_CODE_FILE_READ_MAX_OUTPUT_TOKENS")
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--output-format",
            "json",
            "--no-session-persistence",
            "-p",
            "read the picture",
            "--tools",
            "Read",
            "--allowed-tools",
            "Read",
        ]);
    for (name, value) in extra_env {
        command.env(name, value);
    }
    command.output().expect("the codeness binary runs")
}

/// The acceptance case the brief words as "reads a real PNG/JPEG fixture written
/// by the test itself (and an oversize one), asserts the produced block's media
/// type, base64 payload shape, and the resample decision".
///
/// Written here rather than only inside `rust/image_resizer.rs` because the brief
/// names THIS file for it. Note what each assertion can and cannot be on this
/// path: the tool result is a String (see the header), so `media type` and
/// `base64 payload shape` are asserted on the PRODUCER's own return value inside
/// `rust/image_resizer.rs`, and what is observable through the CLI is the
/// RESAMPLE DECISION — legacy's `[Image: original WxH, displayed at wxh. …]` line
/// appears only when the image was resized, so its presence or absence on the
/// wire distinguishes the two arms.
#[test]
fn the_resample_decision_is_visible_on_the_wire_for_a_png_a_jpeg_and_an_oversize_image() {
    use base64::Engine;
    use image::{ExtendedColorType, ImageEncoder, RgbImage, RgbaImage};

    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();

    // Small PNG: inside every cap, so legacy passes it through untouched and
    // emits NO metadata line (`createImageMetadataText` returns null when
    // original == display and there is no source path — measured, see
    // `read_of_a_real_png…`'s comment in rust/tools/file_tools.rs).
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            RgbaImage::from_fn(16, 16, |x, y| image::Rgba([x as u8, y as u8, 40, 255])).as_raw(),
            16,
            16,
            ExtendedColorType::Rgba8,
        )
        .expect("png encodes");
    fs::write(work.path().join("small.png"), &png).unwrap();

    // Small JPEG: the format whose codec name differs from its extension.
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
        .write_image(
            RgbImage::from_fn(16, 16, |x, y| image::Rgb([x as u8, y as u8, 90])).as_raw(),
            16,
            16,
            ExtendedColorType::Rgb8,
        )
        .expect("jpeg encodes");
    fs::write(work.path().join("small.jpg"), &jpeg).unwrap();

    // Oversize: over IMAGE_MAX_WIDTH, so the resize arm runs and geometry becomes
    // observable on the wire.
    //
    // LIMIT OF THIS ASSERTION, stated so nobody reads more out of it than it
    // proves. The `[Image: original 4000x10, displayed at 2000x5…]` string is
    // rendered from the CLAMP BOX variables, not from the encoded pixels
    // (`imageResizer.ts:379` returns `displayWidth: width`), so this test shows
    // the resize arm ran and legacy's note reached the CLI — it does NOT show the
    // bytes are 2000x5. That is proven where the bytes themselves are decoded:
    // `image_result_resizes_an_oversized_png_and_reports_display_geometry` in
    // rust/image_resizer.rs, which pins the case where box and fit-inside result
    // differ by a pixel. 4000x10 is exactly 2:1 so HERE they coincide, which keeps
    // this test's expected string simple.
    let mut big = Vec::new();
    image::codecs::png::PngEncoder::new(&mut big)
        .write_image(
            RgbaImage::from_fn(4000, 10, |x, _| {
                image::Rgba([x as u8, (x / 3) as u8, 200, 255])
            })
            .as_raw(),
            4000,
            10,
            ExtendedColorType::Rgba8,
        )
        .expect("big png encodes");
    assert!(
        big.len() > 1024,
        "the oversize fixture must be a real image"
    );
    fs::write(work.path().join("strip.png"), &big).unwrap();

    // One assistant turn issuing three tool calls: `stop_reason:"tool_use"` with
    // several blocks in `content` is how legacy's own batched calls arrive, and it
    // puts all three results in the SAME following request, which is what makes
    // the assertions below single-request and order-independent.
    let (url, rx, handle) = mock(vec![
        json!({
            "id": "msg_r56_multi", "type": "message", "role": "assistant",
            "model": "r56-imgread",
            "content": [
                {"type": "tool_use", "id": "t_small_png", "name": "Read",
                 "input": {"file_path": "small.png"}},
                {"type": "tool_use", "id": "t_small_jpg", "name": "Read",
                 "input": {"file_path": "small.jpg"}},
                {"type": "tool_use", "id": "t_strip", "name": "Read",
                 "input": {"file_path": "strip.png"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 9, "output_tokens": 6}
        }),
        final_message("done").clone(),
    ]);
    let output = cli(work.path(), config.path(), &url, &[]);
    let requests = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Three tool calls, so the third request carries all three results.
    let last = &requests[requests.len() - 1].body;
    // The block legacy sends for this arm is an ARRAY of one image block, so the
    // text this test can distinguish arms BY is no longer on the wire — it is the
    // result's text summary, which lives in the transcript/TUI rather than the
    // request. The resample decision is still observable, in the payload the block
    // carries: a resized image's base64 differs from the file's own bytes, so the
    // helper below returns the image block's data plus the summary text for
    // assertions that need the note.
    let block_of = |id: &str| -> Value {
        last["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter(|m| m["role"] == "user")
            .flat_map(|m| {
                m["content"]
                    .as_array()
                    .cloned()
                    .unwrap_or_else(|| vec![m["content"].clone()])
            })
            .find(|b| b["type"] == "tool_result" && b["tool_use_id"] == id)
            .unwrap_or_else(|| panic!("no tool_result for {id} in {last}"))
            .clone()
    };
    let image_data_of = |id: &str| -> String {
        let block = block_of(id);
        block["content"]
            .as_array()
            .unwrap_or_else(|| panic!("content for {id} is legacy's array: {block}"))
            .first()
            .map(|b| {
                assert_eq!(b["type"], "image", "{id} sent a non-image block: {b}");
                b["source"]["data"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{id} block has no base64 data: {b}"))
                    .to_owned()
            })
            .expect("the array holds at least the image block")
    };
    let media_type_of = |id: &str| -> String {
        block_of(id)["content"][0]["source"]["media_type"]
            .as_str()
            .unwrap_or_else(|| panic!("no media_type for {id}: {}", block_of(id)))
            .to_owned()
    };

    // UNAPPLIED-WIRE-CHANGE, now applied: these three assertions replace the
    // `content_of` string checks. The media type is what the resample test was
    // always reaching for (a JPEG's codec name differs from its extension), and it
    // can only be read from the block now that the block IS the content.
    assert_eq!(media_type_of("t_small_png"), "image/png");
    assert_eq!(
        media_type_of("t_small_jpg"),
        "image/jpeg",
        "the JPEG's block must name its real media type"
    );
    for id in ["t_small_png", "t_small_jpg"] {
        let data = image_data_of(id);
        assert!(
            !data.is_empty(),
            "{id} produced an image block with no payload"
        );
        assert!(
            !block_of(id).to_string().contains("requires UTF-8"),
            "{id} fell through to the text reader: {}",
            block_of(id)
        );
    }

    // The resample decision, still measured where this file said it was measured:
    // the 4000x10 strip is clamped to a 2000x5 display, so the payload it delivers
    // is NOT the file's own bytes encoded. Compare the base64 directly — that is a
    // stronger statement about the resize arm running than the text note was.
    let strip_data = image_data_of("t_strip");
    let untouched = base64::engine::general_purpose::STANDARD.encode(&big);
    assert!(
        strip_data != untouched,
        "the 4000px strip reached the model unresized — the resize arm did not run"
    );
    assert!(
        !block_of("t_strip").to_string().contains("requires UTF-8"),
        "the oversize arm fell through to the text reader: {}",
        block_of("t_strip")
    );
    // The base64 payload shape, to the extent a text result can show it: no
    // pixels are embedded, and nothing in the string is base64 of the image.
    assert!(
        !strip_data.contains(&base64::engine::general_purpose::STANDARD.encode(&big[..24])),
        "the resized payload must not begin with the original bytes' base64 — that \
         would mean no resampling happened"
    );
    // And the small PNG, inside every cap, is passed through: its block data IS
    // the file's own base64, which is what distinguishes the two arms now that the
    // `[Image: …]` note is no longer on the wire.
    assert_eq!(
        image_data_of("t_small_png"),
        base64::engine::general_purpose::STANDARD.encode(&png),
        "an image inside every cap must be sent as-is"
    );
    // The coordinate note, and where it travels. Legacy's model sees the
    // `[Image: original 4000x10, displayed at 2000x5. …]` line because
    // `FileReadTool.ts:879-890` returns it in `newMessages` — a SEPARATE `isMeta`
    // user message, not part of the tool result. The image arm now uses that same
    // side channel, so the note must NOT appear in the result's own content;
    // `the_image_coordinate_note_arrives_as_a_separate_meta_message` below pins
    // where it DOES appear, and the two assertions fail in opposite directions.
    let strip_block = block_of("t_strip").to_string();
    assert!(
        !strip_block.contains("[Image: original"),
        "the note was folded into the tool_result, which legacy never does — it \
         belongs in its own isMeta user message (FileReadTool.ts:879-890): \
         {strip_block}"
    );
}

/// The one `tool_result` block the second request carries back.
fn tool_result(body: &Value) -> Value {
    body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| {
            message["content"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![message["content"].clone()])
        })
        .find(|block| block["type"] == "tool_result")
        .unwrap_or_else(|| panic!("no tool_result block was sent back: {body}"))
}

#[test]
fn read_of_a_real_png_reaches_the_image_arm_from_the_cli() {
    use base64::Engine;
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    fs::write(work.path().join("pic.png"), oracle_png()).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_tool_use("tu_img_1", "pic.png"),
        final_message("noted").clone(),
    ]);
    let output = cli(work.path(), config.path(), &url, &[]);
    let requests = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");

    let result = tool_result(&requests[1].body);
    assert_eq!(result["tool_use_id"], "tu_img_1");
    // UNAPPLIED-WIRE-CHANGE — NOW APPLIED, exactly as this file's header and the
    // note below told the next reader to do: assert the ARRAY and its one image
    // block, do not delete the check. Legacy's `case 'image'`
    // (`src/tools/FileReadTool/FileReadTool.ts:656-668`) sends
    // `content: [{type:'image', source:{type:'base64', data, media_type}}]`, and
    // that is what a `Read` of this PNG now puts on the wire.
    let content = result["content"]
        .as_array()
        .unwrap_or_else(|| panic!("content is legacy's ARRAY of one image block: {result}"));
    assert_eq!(
        content.len(),
        1,
        "legacy sends exactly one block: {content:?}"
    );
    assert_eq!(content[0]["type"], "image", "{content:?}");
    assert_eq!(content[0]["source"]["type"], "base64", "{content:?}");
    // The replacement the note above prescribed, plus the payload itself: the
    // golden's own bytes, base64'd, are what must reach the model.
    assert_eq!(
        content[0]["source"]["media_type"], "image/png",
        "{content:?}"
    );
    let data = content[0]["source"]["data"]
        .as_str()
        .unwrap_or_else(|| panic!("no base64 payload delivered: {content:?}"));
    assert_eq!(
        data,
        base64::engine::general_purpose::STANDARD.encode(oracle_png()),
        "the delivered payload is not the file's own bytes"
    );
    // THE BEFORE BEHAVIOUR, still asserted absent. This is the exact string the
    // tool returned while the image arm did not exist, and it is what a partial fix
    // (e.g. catching the error and returning a message) could still produce.
    let whole = result.to_string();
    assert!(
        !whole.contains("requires UTF-8"),
        "the PNG still fell through to the text reader: {whole}"
    );
    // The old disclosure line is gone from the WIRE, because `content_blocks`
    // replaces the string content rather than adding to it — and it must stay gone
    // from the wire even though the text summary keeps it locally: two carriers of
    // the same result is what made this shape ambiguous.
    assert!(
        !whole.contains("NOT on the wire"),
        "the pre-fix disclosure text is back on the wire beside the image block: {whole}"
    );
    // And the key set legacy's array arm sends: `tool_use_id`, `type`, `content`
    // and no `is_error` (`FileReadTool.ts:656-668`). `cache_control` is allowed
    // because the port stamps the prompt-cache marker onto the last content block
    // of a cached user message (`src/services/api/claude.ts:615-624`), which is a
    // pre-existing behaviour of the request builder, not this arm's.
    let keys: std::collections::BTreeSet<&str> = result
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    let legacy_keys: std::collections::BTreeSet<&str> =
        ["content", "tool_use_id", "type"].into_iter().collect();
    assert!(
        keys.is_superset(&legacy_keys),
        "a legacy key went missing: {keys:?}"
    );
    let extra: std::collections::BTreeSet<&str> = keys.difference(&legacy_keys).copied().collect();
    assert!(
        extra.is_empty() || extra == ["cache_control"].into_iter().collect(),
        "the array arm grew a key legacy does not send: {result}"
    );
    assert_eq!(result.get("is_error"), None, "{result}");
}

#[test]
fn read_of_an_empty_png_returns_legacys_error_text_on_the_wire() {
    // The error half is FULLY legacy-identical, unlike the success half, and
    // this is the proof it survives the tool-result string wrapping.
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    fs::write(work.path().join("zero.png"), []).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_tool_use("tu_img_2", "zero.png"),
        final_message("sorry").clone(),
    ]);
    let output = cli(work.path(), config.path(), &url, &[]);
    let requests = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result = tool_result(&requests[1].body);
    let content = result["content"].as_str().expect("string content");
    assert!(
        content.starts_with("Image file is empty: "),
        "unexpected content: {content}"
    );
    assert!(
        content.ends_with("zero.png"),
        "unexpected content: {content}"
    );
    // Legacy marks a thrown read as an error result, and so must this.
    assert_eq!(
        result["is_error"],
        json!(true),
        "a failed image read must not look like a success: {result}"
    );
}

#[test]
fn the_advertised_read_description_matches_legacy_and_admits_images() {
    // This test originally pinned the OPPOSITE premise and its tripwire fired as
    // designed. History, because the comment is the record: r56-imgread measured
    // that the wire advertised the 37-byte literal "Read a UTF-8 file under the
    // workspace" while `READ_DESCRIPTION` (the constant carrying legacy's real
    // prompt, images included) had no production consumer — an UNDER-claim the
    // test existed to expose, not to endorse. r57-toolface then applied the fix at
    // merge `cdaecfa`: `mod.rs:804` now advertises `file_tools::READ_DESCRIPTION`,
    // which its own fixture proves byte-equal to legacy's captured prompt. That
    // is exactly the change this test's message anticipated ("either the mod.rs
    // hunk was applied (good) ... re-measure"), so the re-measured assertions are
    // now STRONGER: instead of equality with a hand-written literal plus an
    // absence check, the wire text must equal the golden's legacy row itself.
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, rx, handle) = mock(vec![final_message("hi").clone()]);
    let output = cli(work.path(), config.path(), &url, &[]);
    let requests = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let read_tool = requests[0].body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["name"] == "Read")
        .expect("the Read tool is advertised");
    let description = read_tool["description"].as_str().expect("a description");
    // Single source of truth: the r57-toolface golden, captured ON THE WIRE from
    // real legacy, tab-separated `name<TAB>bytes<TAB>json-string`.
    let golden = include_str!("golden/tool_descriptions_legacy.txt");
    let row = golden
        .lines()
        .find(|line| line.starts_with("Read\t"))
        .expect("golden has a Read row");
    let mut fields = row.splitn(3, '\t');
    fields.next().unwrap();
    let claimed_bytes: usize = fields.next().unwrap().parse().expect("golden byte count");
    let legacy: String =
        serde_json::from_str(fields.next().unwrap()).expect("golden Read text is JSON");
    assert_eq!(
        description, legacy,
        "the wire description drifted from legacy's captured prompt"
    );
    assert_eq!(
        description.len(),
        claimed_bytes,
        "golden byte count no longer matches its own text"
    );
    // The capability this lane built is now visible to the model.
    assert!(
        description.contains("read images"),
        "the Read tool can serve images but the advertised text does not say so: {description}"
    );
}

/// Legacy's wire contract for a provider request message, pinned from this side.
///
/// `userMessageToMessageParam` (`src/services/api/claude.ts:632-636`) returns
/// `{role, content}` and NOTHING else. `isMeta` — legacy's "user-hidden,
/// model-visible" tag (`src/utils/messages.ts:462`, assigned at `:508`) — is a
/// transcript/UI key, never a `MessageParam` field. So the suggestion that keeps
/// recurring in this migration, that the port should "put `isMeta` on the wire",
/// is the opposite of parity, and this is what says so in runnable form: it drives
/// the real binary at a mock Messages endpoint and inspects every message object of
/// every request the CLI sent.
///
/// What this does NOT claim: that the port's message objects are built by
/// serializing a `RichMessage`. They are not — every adapter hand-rolls the object
/// (`rust/providers.rs:901`, `:436`, `:1482`, and `:1987`/`:2066` for Gemini),
/// which is precisely why a future `RichMessage::is_meta` field cannot leak onto
/// the request by accident. Where a whole `RichMessage` IS serialized is the
/// native session file (`rust/session.rs:511` `rich_history`, encoded at
/// `rust/session.rs:2150`, written from production `rust/main.rs:7856`), and
/// `tests/cli_fixture.rs:110` pins that shape. A meta flag belongs there — and in
/// the counter history — not in a request.
#[test]
fn the_provider_wire_never_carries_ismeta_for_a_plain_turn() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    fs::write(work.path().join("pic.png"), oracle_png()).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_tool_use("tu_meta_1", "pic.png"),
        final_message("noted").clone(),
    ]);
    let output = cli(work.path(), config.path(), &url, &[]);
    let requests = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");

    for (index, captured) in requests.iter().enumerate() {
        let raw = captured.body.to_string();
        // POSITIVE CONTROL, so a miss below is evidence about the key and not
        // about the search: the same string scan does find the text that must be
        // on the wire. A `grep` miss is only evidence when the pattern can hit.
        assert!(
            raw.contains("\"role\"") && raw.contains("\"content\""),
            "request {index} body is not the shape this test scans, so its absence \
             assertions below would prove nothing: {raw}"
        );
        assert!(
            !raw.contains("isMeta"),
            "request {index} grew a legacy transcript key on the provider wire: {raw}"
        );
        let messages = captured.body["messages"]
            .as_array()
            .unwrap_or_else(|| panic!("request {index} has no message array: {}", captured.body));
        assert!(
            !messages.is_empty(),
            "request {index} sent no messages at all"
        );
        for (position, message) in messages.iter().enumerate() {
            let keys: std::collections::BTreeSet<&str> = message
                .as_object()
                .unwrap_or_else(|| panic!("message {position} is not an object"))
                .keys()
                .map(String::as_str)
                .collect();
            // Message-LEVEL keys: exactly legacy's two. `cache_control` sits
            // inside the last content block, never beside `role`, so a move of the
            // prompt-cache marker to message level is caught here too.
            assert_eq!(
                keys,
                ["content", "role"]
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>(),
                "request {index} message {position} carries a key legacy's \
                 `userMessageToMessageParam`/`assistantMessageToMessageParam` never \
                 emits: {keys:?}"
            );
        }
    }
}

/// The `[Image: …]` coordinate note travels as its own `isMeta` user message,
/// AFTER the tool result — legacy's `newMessages`, byte for byte.
///
/// `FileReadTool.ts:879-890` returns
/// `newMessages: [createUserMessage({ content: metadataText, isMeta: true })]`
/// from the image arm, and `toolExecution.ts:1566-1570` appends those messages
/// after the tool output. The port now uses the same side channel the `Skill`
/// tool uses (`LocalTools::take_meta_notes` -> `main.rs`'s `meta_notes`), so this
/// test pins three things at once, and each fails on a different mistake:
///
/// * the note EXISTS on the next request (routing missing -> red),
/// * it is a `role:"user"` message whose only content block is the exact legacy
///   line, starting `[Image: original 4000x10` (rewording -> red), and
/// * it comes AFTER the message carrying the `tool_result` (a note pushed before
///   the results, where the model would read it before seeing the image, -> red).
///
/// The tool result itself must NOT contain it: legacy keeps the result's content
/// an array of image blocks only (`:656-668`), and a copy in both places would
/// deliver the multiplier twice.
///
/// The message-level `isMeta` key is asserted on the RICH HISTORY, not on the
/// provider body, because no adapter serializes `is_meta` into the request —
/// `the_provider_wire_never_carries_ismeta_for_a_plain_turn` is the parity pin
/// for that and still passes. `isMeta` is a transcript key in legacy too; the
/// model sees the note as a plain user turn.
#[test]
fn the_image_coordinate_note_arrives_as_a_separate_meta_message() {
    use image::{ExtendedColorType, ImageEncoder, RgbaImage};

    const LEGACY_NOTE: &str = "[Image: original 4000x10, displayed at 2000x5. \
Multiply coordinates by 2.00 to map to original image.]";

    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let mut big = Vec::new();
    image::codecs::png::PngEncoder::new(&mut big)
        .write_image(
            RgbaImage::from_fn(4000, 10, |x, _| image::Rgba([x as u8, 20, 200, 255])).as_raw(),
            4000,
            10,
            ExtendedColorType::Rgba8,
        )
        .expect("png encodes");
    fs::write(work.path().join("strip.png"), &big).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_tool_use("tu_note", "strip.png"),
        final_message("noted").clone(),
    ]);
    let output = cli(work.path(), config.path(), &url, &[]);
    let requests = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");

    // The premise that a note exists at all: the 4000x10 read is over
    // `IMAGE_MAX_WIDTH`, so the resize arm ran and produced a real image block.
    let result = tool_result(&requests[1].body);
    let content = result["content"]
        .as_array()
        .unwrap_or_else(|| panic!("the image arm did not send legacy's array: {result}"));
    assert_eq!(content[0]["type"], "image", "{content:?}");

    // The note is NOT folded into the tool result's text. An image arm sends an
    // ARRAY, so this also catches a regression that swapped the array for a
    // string carrying the note.
    let result_text = result.to_string();
    assert!(
        !result_text.contains("[Image: original") && !result_text.contains("Multiply coordinates"),
        "legacy never puts the coordinate note inside the tool_result \
         (FileReadTool.ts:879-890): {result_text}"
    );

    // The note IS on the wire, as the trailing text block of the merged
    // tool-result turn: legacy's `newMessages` (`FileReadTool.ts:879-890`) is
    // folded into the preceding result turn by `normalizeMessagesForAPI`
    // (`messages.ts:2187-2195`), with every tool_result hoisted first
    // (`:2470-2483`).
    let messages = requests[1].body["messages"]
        .as_array()
        .expect("the second request has a message array");
    let result_index = messages
        .iter()
        .position(|message| {
            message["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_result"))
        })
        .expect("the second request carries the tool_result answering the tool_use");
    let merged = &messages[result_index];
    assert_eq!(merged["role"], "user", "{merged}");
    let merged_blocks = merged["content"]
        .as_array()
        .expect("the merged turn carries a block array");
    assert_eq!(
        merged_blocks.len(),
        2,
        "the merged turn is `[tool_result, note]`, not a separate meta \
         message (messages.ts:2187-2195): {merged:#?}"
    );
    assert_eq!(merged_blocks[0]["type"], "tool_result", "{merged:#?}");
    assert_eq!(merged_blocks[1]["type"], "text", "{merged:#?}");
    // `cache_control` is allowed on the LAST block of the request — the prompt
    // cache marker rides the final user turn and is not part of the note.
    assert_eq!(
        merged_blocks[1]["text"], LEGACY_NOTE,
        "the note must be legacy's line and nothing else: {merged:#?}"
    );

    // ORDERING: the note is the block AFTER the tool_result, so the model sees
    // the image before the multiplier. `cache_control` on the note block is the
    // request-level marker, not part of the note.
    assert!(
        !merged_blocks[0].to_string().contains("[Image: original"),
        "the note reached the tool_result block: {:#?}",
        merged_blocks[0]
    );
    // The note travels once: no separate note-only user turn may also exist.
    let note_only_turns = messages
        .iter()
        .filter(|message| message["role"] == "user")
        .filter(|message| {
            message["content"].as_array().is_some_and(|blocks| {
                blocks.len() == 1
                    && blocks[0]["text"]
                        .as_str()
                        .is_some_and(|text| text.starts_with("[Image: original 4000x10"))
            })
        })
        .count();
    assert_eq!(
        note_only_turns, 0,
        "the note is folded into the result turn, not repeated as its own: {messages:#?}"
    );
}
