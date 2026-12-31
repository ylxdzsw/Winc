//! 连接的登记与取用、界面线程的限制。

use super::*;

#[test]
fn a_small_save_is_one_write_and_is_not_replayed_on_disconnect() {
    // 对端可能已经收到了整次保存，但传输层未能确认写入。
    struct Lost(mpsc::Sender<Vec<u8>>);
    impl Write for Lost {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.send(data.to_vec()).unwrap();
            Err(io::ErrorKind::ConnectionReset.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let (input, _peer) = io::pipe().unwrap();
    let (out, writes) = mpsc::channel();
    let connection = Connection::attach(input, Lost(out), None);
    let options = crate::fs::SaveOptions {
        expected: Some((None, 0)),
        in_memory: true,
        ..Default::default()
    };
    let error = connection
        .save(b"/note.txt", &options, |out| {
            out.write_all(&vec![1; 60 << 10])
        })
        .unwrap_err();
    assert!(matches!(error, SaveError::Io(e) if e.kind() == io::ErrorKind::BrokenPipe));
    drop(connection);
    let message = writes.try_recv().unwrap();
    assert!(message.len() <= 64 << 10);
    let mut frames = message.as_slice();
    for kind in [kind::SAVE_BEGIN, kind::SAVE_DATA, kind::SAVE_END] {
        assert_eq!(wire::read_frame(&mut frames).unwrap().unwrap().kind, kind);
    }
    assert!(frames.is_empty() && writes.try_recv().is_err());
}

#[test]
fn unknown_targets_are_not_connected_and_blocking_can_be_forbidden() {
    let target = Target::connector("no-such-connection").unwrap();
    let error = connection(&target).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
    disconnect(&target);

    // 限制只作用于调用它的线程。
    let forbidden = std::thread::spawn(move || {
        forbid_blocking();
        connection(&target).err().unwrap().kind()
    });
    assert_eq!(forbidden.join().unwrap(), io::ErrorKind::WouldBlock);
    let target = Target::connector("no-such-connection").unwrap();
    let error = connection(&target).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
}

#[cfg(unix)]
#[test]
fn a_command_that_is_not_the_server_fails_the_handshake() {
    // `true` 立即退出，不应答：握手读到输入结束。
    let error = Connection::spawn(Command::new("true")).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert!(Connection::spawn(Command::new("winc-no-such-program")).is_err());
}

/// 回归：检查被推迟（进程被暂停、系统从睡眠中恢复）后，对端没有动静的时间已超过期限；尚未
/// 探测即记为没有响应时，探测的应答到达后随即解除。
#[test]
fn a_delayed_check_probes_before_marking_the_connection() {
    let start = Instant::now();
    let mut probed = None;
    // 检查被推迟：没有动静的时间已超过期限，尚未探测，只发出探测。
    let late = start + STALL * 3;
    assert_eq!(check(start, &mut probed, late), (false, true));
    // 探测有了应答：不记为没有响应，探测的记录清除。
    let answered = late + Duration::from_millis(1);
    assert_eq!(check(answered, &mut probed, late + PROBE), (false, false));
    assert_eq!(probed, None);
    // 探测之后始终没有动静：达到期限时记为没有响应。
    assert_eq!(check(start, &mut probed, start + PROBE), (false, true));
    assert_eq!(check(start, &mut probed, start + STALL), (true, true));
    // 之后有了动静：恢复。
    let again = start + STALL;
    assert_eq!(check(again, &mut probed, again), (false, false));
    assert_eq!(probed, None);
}

#[test]
fn a_connection_that_stops_answering_is_marked_until_it_answers_again() {
    use std::sync::atomic::AtomicUsize;

    // 对端：应答握手；探测只在 `answering` 为真时应答，其余请求一概不应答。
    let (requests_in, requests_out) = io::pipe().unwrap();
    let (replies_in, mut replies_out) = io::pipe().unwrap();
    let answering = Arc::new(AtomicBool::new(true));
    let peer = Arc::clone(&answering);
    thread::spawn(move || {
        let mut requests = BufReader::new(requests_in);
        while let Ok(Some(frame)) = wire::read_frame(&mut requests) {
            let reply = match frame.kind {
                kind::HELLO => Writer::default().u32(wire::VERSION).finish(),
                kind::PING if peer.load(Ordering::Relaxed) => Vec::new(),
                _ => continue,
            };
            if wire::write_frame(&mut replies_out, kind::OK, frame.id, &reply).is_err() {
                return;
            }
        }
    });
    let connection = Connection::over(replies_in, requests_out).unwrap();
    let changes = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&changes);
    connection.on_stall(move || {
        seen.fetch_add(1, Ordering::Relaxed);
    });
    let target = Target::connector("stalls").unwrap();
    register(target.clone(), connection);
    let until = |wanted: bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while is_stalled(&target) != wanted && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        is_stalled(&target) == wanted
    };

    // 没有请求在等待：对端再安静也不算没有响应。
    thread::sleep(STALL * 2);
    assert!(!is_stalled(&target));

    // 一个迟迟没有应答的请求（如运行很久的命令），探测仍有应答：不算没有响应。
    let waiter = {
        let target = target.clone();
        thread::spawn(move || {
            let path = crate::virtual_path(&target, b"/");
            crate::fs::metadata(path).unwrap_err().kind()
        })
    };
    thread::sleep(STALL * 2);
    assert!(!is_stalled(&target));
    assert_eq!(changes.load(Ordering::Relaxed), 0);

    // 探测也没有应答：记为没有响应，连接仍然保留；恢复应答后随即解除。
    answering.store(false, Ordering::Relaxed);
    assert!(until(true));
    assert!(is_connected(&target));
    answering.store(true, Ordering::Relaxed);
    assert!(until(false));
    assert_eq!(changes.load(Ordering::Relaxed), 2);

    disconnect(&target);
    assert_eq!(waiter.join().unwrap(), io::ErrorKind::BrokenPipe);
}
