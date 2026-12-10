#![cfg(target_os = "linux")]

use std::{fs, process::Command};

#[test]
fn linux_help_lists_recording_and_streaming() {
    let output = Command::new(env!("CARGO_BIN_EXE_midulive"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for option in ["--gui", "--record", "--stream", "--no-mic"] {
        assert!(help.contains(option), "falta {option}:\n{help}");
    }
}

#[test]
fn recording_never_replaces_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let recording = dir.path().join("existing.mp4");
    fs::write(&recording, b"previous recording").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_midulive"))
        .arg("--record")
        .arg(&recording)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("ya existe"));
    assert_eq!(fs::read(&recording).unwrap(), b"previous recording");
}

#[test]
fn streaming_requires_a_key_before_opening_the_desktop_portal() {
    let output = Command::new(env!("CARGO_BIN_EXE_midulive"))
        .args(["--stream", "rtmp://127.0.0.1/live"])
        .env_remove("MIDULIVE_STREAM_KEY")
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("falta la clave de emisión"));
}

#[test]
fn previews_an_obs_profile_without_writing_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let obs = dir.path().join("obs-studio");
    let profile = obs.join("basic/profiles/Prueba");
    let scenes = obs.join("basic/scenes");
    fs::create_dir_all(&profile).unwrap();
    fs::create_dir_all(&scenes).unwrap();
    fs::write(profile.join("basic.ini"), "[Video]\nOutputCX=1280\nOutputCY=720\n").unwrap();
    fs::write(scenes.join("Prueba.json"), r#"{"sources":[]}"#).unwrap();

    let config = dir.path().join("midulive-config");
    let output = Command::new(env!("CARGO_BIN_EXE_midulive"))
        .args(["--import-obs", "--dry-run", "--obs-dir"])
        .arg(&obs)
        .env("MIDULIVE_CONFIG_DIR", &config)
        .output()
        .unwrap();

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(report.contains("1280×720"), "{report}");
    assert!(!config.exists());
}

#[test]
fn rejects_an_obs_import_without_dry_run() {
    let output = Command::new(env!("CARGO_BIN_EXE_midulive"))
        .arg("--import-obs")
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--dry-run"));
}
