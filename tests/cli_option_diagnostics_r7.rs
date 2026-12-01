use std::process::Command;

/// R7 L7-D: real-binary acceptance for cli-GEN-2/3, cli-034/048/087/089.
/// Commander wording with the Rust-only none/auto choices appended for effort.
#[test]
fn commander_option_value_diagnostics_are_exact_on_the_real_binary() {
    let cases = [
        (
            &["--agent"][..],
            "error: option '--agent <agent>' argument missing\n",
        ),
        (
            &["--verbose=bogus", "-p", "hi"][..],
            "error: unknown option '--verbose=bogus'\n",
        ),
        (
            &["--effort", "bogus"][..],
            "error: option '--effort <level>' argument 'bogus' is invalid. It must be one of: low, medium, high, max, none, auto\n",
        ),
        (
            &["--input-format", "bogus"][..],
            "error: option '--input-format <format>' argument 'bogus' is invalid. Allowed choices are text, stream-json.\n",
        ),
        (
            &["--teammate-mode", "bogus"][..],
            "error: option '--teammate-mode <mode>' argument 'bogus' is invalid. Allowed choices are auto, tmux, in-process.\n",
        ),
        (
            &["--thinking", "bogus"][..],
            "error: option '--thinking <mode>' argument 'bogus' is invalid. Allowed choices are enabled, adaptive, disabled.\n",
        ),
    ];
    let home = tempfile::tempdir().expect("isolated HOME");
    for (args, expected) in cases {
        let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
        command.env_clear().current_dir(home.path()).args(args);
        for name in ["PATH", "PATHEXT", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let output = command
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("CLAUDEX_CONFIG_DIR", home.path().join("config"))
            .env("CLAUDE_CONFIG_DIR", home.path().join("legacy-config"))
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("CLAUDEX_BASE_URL", "http://127.0.0.1:9")
            .env("DOGE_BASE_URL", "http://127.0.0.1:9")
            .env("ANTHROPIC_API_KEY", "sk-ant-mock")
            .env("CLAUDEX_API_KEY", "sk-mock")
            .env("NO_COLOR", "1")
            .env("TERM", "dumb")
            .output()
            .expect("run real claudex binary");
        assert_eq!(output.status.code(), Some(1), "argv={args:?}");
        assert!(output.stdout.is_empty(), "argv={args:?}");
        assert_eq!(output.stderr, expected.as_bytes(), "argv={args:?}");
    }
}
