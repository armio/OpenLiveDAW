//! Runs the `oldaw` binary against the simulated device.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn oldaw() -> Command {
    Command::new(env!("CARGO_BIN_EXE_oldaw"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn assert_ok(output: &Output, what: &str) -> String {
    assert!(
        output.status.success(),
        "{what} failed with {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        text(&output.stdout),
        text(&output.stderr)
    );
    text(&output.stdout)
}

fn wav_files(session_dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(session_dir.join("Audio"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "wav"))
        .collect();
    files.sort();
    files
}

#[test]
fn record_then_info_and_recover() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("show");
    let out = oldaw()
        .args(["record", "--dir"])
        .arg(&dir)
        .args(["--name", "Club Night", "--backend", "sim", "--tracks", "6"])
        .args(["--bits", "24", "--rate", "48000", "--seconds", "1"])
        .output()
        .unwrap();
    let stdout = assert_ok(&out, "oldaw record");
    assert!(
        stdout.contains("recording 6 tracks at 48000 Hz"),
        "{stdout}"
    );
    assert!(
        stdout.contains("rec 00:00:01"),
        "a status line per second: {stdout}"
    );
    assert!(
        stdout.contains("take 1:") && stdout.contains("complete"),
        "{stdout}"
    );

    let session_file = dir.join("Club Night.oldaw");
    assert!(session_file.is_file());
    let files = wav_files(&dir);
    assert_eq!(files.len(), 6);
    for file in &files {
        // About one second of 24-bit mono audio.
        let len = std::fs::metadata(file).unwrap().len();
        assert!(
            len > 48_000 * 3 * 8 / 10,
            "{} is only {len} bytes",
            file.display()
        );
    }

    let out = oldaw().arg("info").arg(&session_file).output().unwrap();
    let info = assert_ok(&out, "oldaw info");
    assert!(info.contains("session  Club Night"), "{info}");
    assert!(info.contains("48000 Hz"), "{info}");
    assert!(
        info.contains("tracks (6)") && info.contains("Ch 6"),
        "{info}"
    );
    assert!(
        info.contains("takes (1)") && info.contains("complete"),
        "{info}"
    );
    assert!(info.contains("dropouts 0"), "{info}");
    assert!(info.contains("take start"), "{info}");

    let out = oldaw()
        .arg("recover")
        .arg(&session_file)
        .args(&files)
        .output()
        .unwrap();
    let report = assert_ok(&out, "oldaw recover");
    assert!(report.contains("nothing to recover"), "{report}");
    assert_eq!(report.matches("nothing to repair").count(), 6, "{report}");

    // Recovery of a healthy session changes nothing.
    let out = oldaw().arg("info").arg(&session_file).output().unwrap();
    assert_eq!(assert_ok(&out, "oldaw info"), info);
}

#[test]
fn recover_repairs_a_file_whose_header_was_never_finalized() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("show");
    let out = oldaw()
        .args(["record", "--dir"])
        .arg(&dir)
        .args([
            "--name",
            "Cut",
            "--backend",
            "sim",
            "--tracks",
            "1",
            "--seconds",
            "0.5",
        ])
        .output()
        .unwrap();
    assert_ok(&out, "oldaw record");
    let file = wav_files(&dir).remove(0);
    // Half a frame of extra bytes, as a crash in the middle of a write leaves them.
    let mut bytes = std::fs::read(&file).unwrap();
    bytes.extend_from_slice(&[0u8; 301]);
    std::fs::write(&file, &bytes).unwrap();

    let out = oldaw().arg("recover").arg(&file).output().unwrap();
    let report = assert_ok(&out, "oldaw recover");
    assert!(report.contains("repaired"), "{report}");
    let out = oldaw().arg("recover").arg(&file).output().unwrap();
    let report = assert_ok(&out, "second oldaw recover");
    assert!(report.contains("nothing to repair"), "{report}");
}

#[test]
fn playback_runs_to_the_end_of_the_session() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("show");
    let out = oldaw()
        .args(["record", "--dir"])
        .arg(&dir)
        .args([
            "--name",
            "Play",
            "--backend",
            "sim",
            "--tracks",
            "2",
            "--seconds",
            "1",
        ])
        .output()
        .unwrap();
    assert_ok(&out, "oldaw record");
    let out = oldaw()
        .arg("play")
        .arg(dir.join("Play.oldaw"))
        .args(["--backend", "sim", "--from", "0.6"])
        .output()
        .unwrap();
    let stdout = assert_ok(&out, "oldaw play");
    assert!(stdout.contains("to 2 outputs of Sim 64"), "{stdout}");
    assert!(stdout.contains("stopped at 00:00:01"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn ctrl_c_finalizes_the_recording() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("show");
    let child = oldaw()
        .args(["record", "--dir"])
        .arg(&dir)
        .args(["--name", "Endless", "--backend", "sim", "--tracks", "2"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until audio is on its way to disk, then interrupt.
    let session_file = dir.join("Endless.oldaw");
    let started = std::time::Instant::now();
    while wav_files_or_none(&dir) < 2 {
        assert!(started.elapsed().as_secs() < 20, "recording never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::thread::sleep(std::time::Duration::from_millis(400));
    // SAFETY: sending a signal to our own child process.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    let out = child.wait_with_output().unwrap();
    let stdout = assert_ok(&out, "interrupted oldaw record");
    assert!(
        stdout.contains("take 1:") && stdout.contains("complete"),
        "{stdout}"
    );
    assert!(text(&out.stderr).contains("interrupted"));

    let out = oldaw().arg("info").arg(&session_file).output().unwrap();
    let info = assert_ok(&out, "oldaw info");
    assert!(
        info.contains("takes (1)") && info.contains("complete"),
        "{info}"
    );
    assert!(
        !info.contains("in the journal"),
        "the session was saved: {info}"
    );
    for file in wav_files(&dir) {
        let out = oldaw().arg("recover").arg(&file).output().unwrap();
        let report = assert_ok(&out, "oldaw recover");
        assert!(report.contains("nothing to repair"), "{report}");
    }
}

#[cfg(unix)]
fn wav_files_or_none(dir: &Path) -> usize {
    if dir.join("Audio").is_dir() {
        wav_files(dir).len()
    } else {
        0
    }
}

#[test]
fn mistakes_are_reported_with_a_reason() {
    let out = oldaw().arg("frobnicate").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("unknown command"));

    let out = oldaw().args(["record", "--name", "x"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("--dir is required"));

    let tmp = tempfile::tempdir().unwrap();
    let out = oldaw()
        .args(["record", "--dir"])
        .arg(tmp.path().join("s"))
        .args([
            "--name",
            "x",
            "--backend",
            "sim",
            "--device",
            "Sim 64",
            "--tracks",
            "100",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("64 inputs"),
        "{}",
        text(&out.stderr)
    );
    assert!(
        !tmp.path().join("s").exists(),
        "nothing is created on a refused start"
    );

    let out = oldaw()
        .arg("info")
        .arg(tmp.path().join("missing.oldaw"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));

    let out = oldaw().arg("devices").output().unwrap();
    assert!(assert_ok(&out, "oldaw devices").contains("Sim 64"));
}
