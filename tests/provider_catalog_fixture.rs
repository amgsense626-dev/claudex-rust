//! Real command paths with isolated homes and fake credentials only.
#![cfg(not(target_os = "macos"))]

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use serde_json::{Value, json};

fn cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
        .env("CLAUDEX_CONFIG_DIR", root.join("rust"))
        .env("CLAUDE_CONFIG_DIR", root.join("doge"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"));
    command
}

fn initialize(root: &Path) {
    for name in ["rust", "doge", "home"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
}

fn store(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn load(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stdout.contains("fake-"), "{stdout}");
    assert!(!stderr.contains("fake-"), "{stderr}");
    stdout
}

#[test]
fn doge_catalog_selection_round_trips_without_copying_keys_into_global() {
    let dir = tempfile::tempdir().unwrap();
    initialize(dir.path());
    let global_path = dir.path().join("doge/.claude.json");
    let secure_path = dir.path().join("doge/.credentials.json");
    let global = json!({
        "currentCustomApiProviderId":"a",
        "customApiProviders":[
            {"id":"a","name":"Catalog First","provider":"anthropic","model":"shared"},
            {"id":"b","name":"Catalog Second","provider":"openai","model":"shared",
             "savedModels":["next"],"unknown":{"keep":[1,true]}}
        ],
        "future":{"preserved":true},
        "customApiKeyResponses":{"approved":["existing-fingerprint"],"rejected":["unchanged"]}
    });
    let secure = json!({
        "otherToken":"fake-unrelated",
        "customApiEndpoint":{"currentProviderId":"a","future":[2,3],"providers":[
            {"id":"a","apiKey":"fake-first","model":"shared"},
            {"id":"b","apiKey":" fake-second-\n\\\" ","model":"shared",
             "savedModels":["next"],"future":false}
        ]}
    });
    store(&global_path, &global);
    store(&secure_path, &secure);
    let listed = success(cli(dir.path()).arg("provider").output().unwrap());
    assert!(listed.find("Catalog First").unwrap() < listed.find("Catalog Second").unwrap());
    let switched = success(
        cli(dir.path())
            .args(["provider", "use", "b"])
            .output()
            .unwrap(),
    );
    assert!(switched.contains("b") || switched.contains("Catalog Second"));
    let mut expected_global = global;
    expected_global["currentCustomApiProviderId"] = json!("b");
    let mut expected_secure = secure;
    expected_secure["customApiEndpoint"]["currentProviderId"] = json!("b");
    assert_eq!(load(&global_path), expected_global);
    assert_eq!(load(&secure_path), expected_secure);
    assert!(!fs::read_to_string(&global_path).unwrap().contains("fake-"));
    assert!(!dir.path().join("rust/config.json").exists());
    let info = success(cli(dir.path()).args(["provider", "info"]).output().unwrap());
    assert!(info.contains("Catalog Second"), "{info}");
    assert!(info.contains("shared"), "{info}");
    assert!(!info.contains("Catalog First"), "{info}");
}

#[test]
fn empty_native_provider_array_does_not_hide_doge_catalog() {
    let dir = tempfile::tempdir().unwrap();
    initialize(dir.path());
    let native_path = dir.path().join("rust/config.json");
    let native = json!({"providers":[],"current_provider_id":"stale","future":true});
    store(&native_path, &native);
    store(
        &dir.path().join("doge/.claude.json"),
        &json!({
            "customApiProviders":[{"id":"doge","name":"Doge Fixture","model":"shared"}]
        }),
    );
    store(
        &dir.path().join("doge/.credentials.json"),
        &json!({
            "customApiEndpoint":{"providers":[{"id":"doge","apiKey":"fake-doge"}]}
        }),
    );
    let listed = success(cli(dir.path()).arg("provider").output().unwrap());
    assert!(listed.contains("Doge Fixture"), "{listed}");
    success(
        cli(dir.path())
            .args(["provider", "use", "doge"])
            .output()
            .unwrap(),
    );
    assert_eq!(load(&native_path), native);
    assert_eq!(
        load(&dir.path().join("doge/.claude.json"))["currentCustomApiProviderId"],
        "doge"
    );
}

#[test]
fn native_selection_preserves_unknown_fields_and_does_not_mutate_doge() {
    let dir = tempfile::tempdir().unwrap();
    initialize(dir.path());
    let native_path = dir.path().join("rust/custom.settings");
    let native = json!({
        "current_provider_id":"a",
        "providers":[
            {"id":"a","name":"Native First","model":"shared","api_key_env":"FIXTURE_FIRST_KEY"},
            {"id":"b","name":"Native Second","model":"shared","api_key_env":"FIXTURE_SECOND_KEY",
             "saved_models":["next"],"apiKey":"fake-unknown-secret","future":{"keep":true}}
        ],
        "future":{"token":" fake-unrelated\n "}
    });
    store(&native_path, &native);
    let doge_path = dir.path().join("doge/.claude.json");
    store(&doge_path, &json!({"untouched":true}));
    let doge_before = fs::read(&doge_path).unwrap();
    let mut command = cli(dir.path());
    command.args([
        "--settings",
        native_path.to_str().unwrap(),
        "provider",
        "use",
        "b",
    ]);
    success(command.output().unwrap());
    let mut expected = native;
    expected["current_provider_id"] = json!("b");
    assert_eq!(load(&native_path), expected);
    assert_eq!(fs::read(&doge_path).unwrap(), doge_before);
    let output = success(
        cli(dir.path())
            .args([
                "--settings",
                native_path.to_str().unwrap(),
                "provider",
                "info",
            ])
            .output()
            .unwrap(),
    );
    assert!(output.contains("Native Second"), "{output}");
    assert!(output.contains("shared"), "{output}");
    assert!(!output.contains("FIXTURE_SECOND_KEY"), "{output}");
}

#[test]
fn unknown_selection_leaves_both_doge_stores_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    initialize(dir.path());
    let global_path = dir.path().join("doge/.claude.json");
    let secure_path = dir.path().join("doge/.credentials.json");
    store(
        &global_path,
        &json!({"customApiProviders":[{"id":"a","name":"One"}]}),
    );
    store(
        &secure_path,
        &json!({
            "customApiEndpoint":{"providers":[{"id":"a","apiKey":"fake-key"}]}
        }),
    );
    let global_before = fs::read(&global_path).unwrap();
    let secure_before = fs::read(&secure_path).unwrap();
    let output = cli(dir.path())
        .args(["provider", "use", "missing"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("fake-key"));
    assert_eq!(fs::read(&global_path).unwrap(), global_before);
    assert_eq!(fs::read(&secure_path).unwrap(), secure_before);
}
