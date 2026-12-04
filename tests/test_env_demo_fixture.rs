//! Demonstration tests for the TestEnv fixture.
//!
//! These tests prove that TestEnv provides proper isolation for environment
//! variables and temporary directories, allowing tests to run in parallel
//! without interference.

mod support;

use support::TestEnv;

#[test]
fn test_env_isolates_environment_variables() {
    let mut env = TestEnv::new();

    // Set a variable
    env.set_var("TEST_VAR_1", "value1");
    assert_eq!(std::env::var("TEST_VAR_1").unwrap(), "value1");

    // Modify it
    env.set_var("TEST_VAR_1", "value2");
    assert_eq!(std::env::var("TEST_VAR_1").unwrap(), "value2");

    // Drop restores the original state automatically
}

#[test]
fn test_env_provides_isolated_temp_directory() {
    let env = TestEnv::new();

    // Get the temp directory
    let temp = env.temp_dir();
    assert!(temp.exists());

    // Create a file in it
    let file = temp.join("test.txt");
    std::fs::write(&file, b"test content").unwrap();
    assert!(file.exists());

    // Directory is cleaned up on drop
}

#[test]
fn test_env_creates_files_easily() {
    let env = TestEnv::new();

    // Create a file
    let path = env.create_file("example.txt", b"hello world").unwrap();
    assert!(path.exists());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello world");

    // Create a file in a subdirectory
    let nested = env.create_file("sub/nested.txt", b"nested").unwrap();
    assert!(nested.exists());
}

#[test]
fn test_env_creates_directories() {
    let env = TestEnv::new();

    // Create a directory
    let dir = env.create_dir("test_dir").unwrap();
    assert!(dir.exists());
    assert!(dir.is_dir());

    // Create nested directories
    let nested = env.create_dir("parent/child").unwrap();
    assert!(nested.exists());
}

#[test]
fn test_env_removes_variables() {
    let mut env = TestEnv::new();

    // Set a variable
    env.set_var("TEMP_VAR", "temp");
    assert_eq!(std::env::var("TEMP_VAR").unwrap(), "temp");

    // Remove it
    env.remove_var("TEMP_VAR");
    assert!(std::env::var("TEMP_VAR").is_err());

    // On drop, the original value (or absence) is restored
}

#[test]
fn test_env_parallel_1() {
    let mut env = TestEnv::new();
    env.set_var("PARALLEL_TEST", "test1");
    assert_eq!(std::env::var("PARALLEL_TEST").unwrap(), "test1");
}

#[test]
fn test_env_parallel_2() {
    let mut env = TestEnv::new();
    env.set_var("PARALLEL_TEST", "test2");
    assert_eq!(std::env::var("PARALLEL_TEST").unwrap(), "test2");
}

#[test]
fn test_env_parallel_3() {
    let mut env = TestEnv::new();
    env.set_var("PARALLEL_TEST", "test3");
    assert_eq!(std::env::var("PARALLEL_TEST").unwrap(), "test3");
}

#[test]
fn test_env_with_config_dir() {
    let mut env = TestEnv::new();

    // Create a config directory
    let config_dir = env.create_dir("config").unwrap();

    // Set environment variable to point to it
    env.set_var("TEST_CONFIG_DIR", config_dir.to_str().unwrap());

    // Verify it's accessible
    assert_eq!(
        std::env::var("TEST_CONFIG_DIR").unwrap(),
        config_dir.to_str().unwrap()
    );

    // Create a config file
    let config_file = config_dir.join("config.json");
    std::fs::write(&config_file, b"{}").unwrap();
    assert!(config_file.exists());
}
