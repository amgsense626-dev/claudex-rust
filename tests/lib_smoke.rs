//! Integration test verifying external crates can link against the newly
//! exposed leaf modules in the codeness library target.

#[test]
fn qr_module_accessible() {
    // Verify the qr module is exposed and its render_utf8 function works.
    use codeness::qr::render_utf8;

    // render_utf8 expects QR code matrix data as input.
    // Pass a minimal valid input to verify the function is callable.
    let result = render_utf8("test");

    // The function returns Option<String>; verify it's accessible.
    // (It may return None for invalid input, which is expected behavior.)
    assert!(result.is_none() || !result.unwrap().is_empty());
}

#[test]
fn runtime_module_accessible() {
    // Verify the runtime module is exposed and its block_on function works.
    use codeness::runtime::block_on;

    // block_on executes an async block synchronously.
    let result = block_on(async { 42 });

    // Verify the function executed and returned the expected value.
    assert_eq!(result, 42);
}

#[test]
fn words_module_accessible() {
    // Verify the words module is exposed and can generate word slugs.
    use codeness::words::{SystemRng, generate_word_slug};

    let mut rng = SystemRng;

    // Generate a random two-word slug using the public API.
    let slug = generate_word_slug(&mut rng);

    // Should return a non-empty string in "adjective-noun" format.
    assert!(!slug.is_empty());
    assert!(slug.contains('-'));
}
