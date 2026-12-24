use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::test_util::{loopback, scratch};

#[test]
fn detect_only_probes_help_in_a_project() {
    let root = scratch("detect");
    let program = root.join("mu");
    fs::write(
        &program,
        r#"#!/bin/sh
[ -z "${MU_SESSION_ID+x}${MU_PARENT_SESSION_ID+x}" ] || exit 1
case "$1" in
  --help) echo jsonl;;
  sessions) echo '[]';;
  *) : >unexpected; exit 1;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let shell = |home: &Path| {
        Shell::with_vars(vec![
            ("PATH".into(), root.as_os_str().into()),
            ("HOME".into(), home.as_os_str().into()),
            ("MU_SESSION_ID".into(), "test".into()),
            ("MU_PARENT_SESSION_ID".into(), "test".into()),
        ])
    };
    let local = shell(Path::new("/"));
    assert!(Client::detect(&root, &local).is_none());
    fs::create_dir(root.join(".mu")).unwrap();
    assert!(Client::detect(&root, &shell(&root)).is_none());
    let client = Client::detect(&root, &local).unwrap();
    assert_eq!(client.capture(&["sessions", "--json"]).unwrap(), "[]\n");
    assert!(!root.join("unexpected").exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn local_and_connector_preserve_jsonl_and_exit_status() {
    let target = loopback("mu-stream");
    let local = Client {
        root: "/".into(),
        program: "/bin/sh".into(),
        host: Host::Local(Shell::with_vars(Vec::new())),
    };
    let remote = Client {
        root: winc_backend::virtual_path(&target, b"/"),
        program: "/bin/sh".into(),
        host: Host::Remote(None),
    };
    let input = format!(
        "{{\"assistant\":\"{}\"}}\n{{\"trap\":{{}}}}\n",
        "a".repeat(200_000)
    );
    for client in [local, remote] {
        let mut events = Vec::new();
        let code = client
            .stream(
                &["-c", "echo warning >&2; /bin/cat; exit 3"],
                input.as_bytes(),
                &Cancel::default(),
                |event| events.push(event),
            )
            .unwrap();
        assert_eq!(code, 3);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0].as_object().unwrap()["assistant"]
                .as_str()
                .unwrap()
                .len(),
            200_000
        );
        assert_eq!(
            client.stream(
                &["-c", "echo busy >&2; exit 1"],
                &[],
                &Cancel::default(),
                |_| unreachable!()
            ),
            Err("busy".to_owned())
        );
        let cancel = Cancel::default();
        let stop = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            stop.cancel();
        });
        let start = Instant::now();
        assert!(
            client
                .stream(
                    &["-c", "exec /bin/sleep 10"],
                    &[],
                    &cancel,
                    |_| unreachable!()
                )
                .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
