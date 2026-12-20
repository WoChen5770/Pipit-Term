use std::time::Duration;

use pipit_core::{AdbConfig, AdbSettings, AdbTarget};
use tokio_util::sync::CancellationToken;

use super::*;

#[cfg(unix)]
fn fixture(script: &str) -> (tempfile::TempDir, Adb) {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let program = directory.path().join("Android Tools 中文 adb");
    std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let adb = Adb::new(&AdbSettings {
        program: Some(program),
    });
    (directory, adb)
}

#[cfg(unix)]
#[tokio::test]
async fn device_selection_never_falls_back_and_preserves_authorization() {
    let (_directory, adb) = fixture(
        r#"
case "$1" in
devices) printf 'List of devices attached\nfirst device model:Same_Model\nsecond unauthorized model:Same_Model\n' ;;
-s) [ "$2" = first ] && [ "$3" = shell ] && exit 0; exit 1 ;;
esac
"#,
    );
    let ready = AdbConfig {
        target: AdbTarget::usb("first").unwrap(),
    };
    assert_eq!(adb.prepare(&ready).await.unwrap().serial, "first");
    for (serial, reason) in [("absent", "not found"), ("second", "unauthorized")] {
        let config = AdbConfig {
            target: AdbTarget::usb(serial).unwrap(),
        };
        assert!(
            adb.prepare(&config)
                .await
                .unwrap_err()
                .to_string()
                .contains(reason)
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn connect_checks_the_response_even_with_a_zero_exit_status() {
    let (_directory, adb) = fixture("printf 'failed to connect to device\n'");
    assert!(adb.connect("192.0.2.1:5555").await.is_err());
    assert!(adb.connect("192.0.2.1").await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn pairing_uses_stdin_and_never_places_the_code_in_arguments_or_errors() {
    let (_directory, adb) = fixture(
        r#"
[ "$1" = pair ] && [ "$2" = 192.0.2.1:43811 ] && [ "$#" = 2 ] || exit 1
read -r pairing_code
[ "$pairing_code" = 123456 ] || exit 1
printf 'Successfully paired to 192.0.2.1:43811\n'
"#,
    );
    adb.pair("192.0.2.1:43811", "123456").await.unwrap();
    assert!(adb.pair("192.0.2.1:43811", "bad").await.is_err());
    let (_directory, failure) =
        fixture("read -r pairing_code; printf '%s' \"$pairing_code\" >&2; exit 1");
    let error = failure
        .pair("192.0.2.1:43811", "123456")
        .await
        .unwrap_err()
        .to_string();
    assert!(!error.contains("123456"));
}

#[cfg(unix)]
#[tokio::test]
async fn bounded_runner_drains_stderr_and_reports_real_failure() {
    let (_directory, adb) = fixture("printf 'device unauthorized' >&2; exit 1");
    let error = adb.devices().await.unwrap_err().to_string();
    assert!(error.contains("unauthorized"));
    let (_directory, large) = fixture("exec /usr/bin/yes stderr-overflow >&2");
    let error = large.devices().await.unwrap_err().to_string();
    assert!(error.contains("size"));
    let (_directory, large) = fixture("exec /usr/bin/yes stdout-overflow");
    assert!(
        large
            .run(
                large.command(None).unwrap().arg("devices"),
                32,
                Duration::from_secs(2)
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("size")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_and_timeout_terminate_and_reap_the_owned_process() {
    let (_directory, adb) = fixture("exec /bin/sleep 30");
    let cancel = CancellationToken::new();
    let operation = adb.clone().with_cancellation(cancel.clone());
    let task = tokio::spawn(async move { operation.devices().await });
    tokio::time::sleep(Duration::from_millis(40)).await;
    cancel.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("canceled"));
    let error = adb
        .run(
            adb.command(None).unwrap().arg("devices"),
            32,
            Duration::from_millis(40),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("timed out"));
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_is_scoped_to_the_owned_client_and_not_the_shared_tool() {
    let (_directory, adb) =
        fixture("printf 'List of devices attached\nfirst device model:Phone\n'");
    let cancel = CancellationToken::new();
    let operation = adb.clone().with_cancellation(cancel.clone());
    cancel.cancel();
    assert!(operation.devices().await.is_err());
    assert_eq!(adb.devices().await.unwrap()[0].serial, "first");
}

#[test]
fn invalid_explicit_tool_path_is_retained() {
    let program = PathBuf::from("/not/a/real/adb");
    assert_eq!(
        Adb::new(&AdbSettings {
            program: Some(program.clone())
        })
        .program(),
        program
    );
}
