use super::*;
use serde_json::{Value, json};

// Tests of adopting, reconnecting to and replacing holders.
mod holders;

#[tokio::test(start_paused = true)]
async fn expiring_an_ended_terminals_image_wait_does_not_recreate_its_gate() {
    let (core, root) = test_core();
    core.lock().image_deadlines.insert(1, (1, tokio::time::Instant::now()));
    let timer = tokio::spawn(core.clone().expire_image_answers());
    tokio::task::yield_now().await;
    assert!(core.lock().image_deadlines.is_empty());
    let gate_recreated = core.lock().gates.contains_key(&1);
    timer.abort();
    let _ = timer.await;
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
    assert!(!gate_recreated);
}

#[tokio::test(start_paused = true)]
async fn image_streams_share_one_timer_task_and_keep_the_latest_deadline() {
    use crate::viewers::{AttachRequest, Display};
    let (core, root) = test_core();
    let (writer, frames) = mpsc::channel();
    let (bye, _) = mpsc::channel();
    let id = {
        let mut st = core.lock();
        let id =
            st.reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        st.screens.insert(id, Screen::new(80, 24, 1 << 20));
        st.holders.push(Link { writer, pid: 0, instance: "fake".into(), current: true, bye, bye_rx: None });
        id
    };
    let viewer = Arc::new(crate::wire::Conn::default());
    let attach = || {
        core.attach(
            &viewer,
            id,
            AttachRequest {
                observe: false,
                resize_notifications: false,
                size_control: false,
                history: 0,
                size: (80, 24),
                display: Display::default(),
                resumed: false,
            },
        )
        .unwrap()
    };
    let channel = attach();
    while frames.try_recv().is_ok() {}
    let runtime = tokio::runtime::Handle::current();
    let baseline = runtime.metrics().num_alive_tasks();
    let timer = tokio::spawn(core.clone().expire_image_answers());
    let probe = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";
    for _ in 0..1000 {
        core.output(&mut core.lock(), id, probe);
        core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c"));
        assert!(frames.try_recv().is_err());
        assert_eq!(core.lock().image_deadlines.len(), 1);
        assert_eq!(runtime.metrics().num_alive_tasks(), baseline + 1);
    }
    // An old, answered wait cannot release a newer unanswered one.
    let wait = crate::relay::image_answer_wait();
    tokio::time::advance(wait / 2).await;
    core.output(&mut core.lock(), id, probe);
    tokio::task::yield_now().await;
    tokio::time::advance(wait / 2 + Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert!(frames.try_recv().is_err());
    tokio::time::advance(wait / 2).await;
    tokio::task::yield_now().await;
    assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\x1b[?62;22c"));
    assert!(core.lock().image_deadlines.is_empty());
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\x1b_Gi=31;OK\x1b\\"));
    // A complete answer received while input is gated owns its following DA1.
    for expire_before_release in [false, true] {
        core.lock().gates.entry(id).or_default().set_busy(true);
        core.output(&mut core.lock(), id, probe);
        core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
        assert!(frames.try_recv().is_err());
        if expire_before_release {
            tokio::time::advance(wait * 2).await;
            tokio::task::yield_now().await;
            assert!(frames.try_recv().is_err(), "expiry cannot overtake a queued answer");
        }
        let held = core.lock().gates.get_mut(&id).unwrap().set_busy(false);
        assert_eq!(held, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c");
    }
    // The program can write DA1 in a later output chunk, after its answer was queued.
    core.lock().gates.entry(id).or_default().set_busy(true);
    core.output(&mut core.lock(), id, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\");
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    core.output(&mut core.lock(), id, b"\x1b[c\x1b[6n\x1b[5n");
    assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\x1b[1;1R"));
    assert!(frames.try_recv().is_err(), "later DA1 and 0n cannot overtake a queued answer");
    let held = core.lock().gates.get_mut(&id).unwrap().set_busy(false);
    assert_eq!(held, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[0n");
    core.lock().gates.entry(id).or_default().set_busy(true);
    core.output(&mut core.lock(), id, probe);
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    core.output(&mut core.lock(), id, b"\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
    tokio::time::advance(wait * 2).await;
    tokio::task::yield_now().await;
    assert!(frames.try_recv().is_err(), "a later expiry cannot overtake an earlier queued answer");
    let held = core.lock().gates.get_mut(&id).unwrap().set_busy(false);
    assert_eq!(held, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[?62;22c");
    core.output(&mut core.lock(), id, probe);
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=99;O", true);
    assert_eq!(
        frames.try_recv().unwrap(),
        proto::frame(proto::INPUT, id, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b_Gi=99;O")
    );
    core.viewer_input(&viewer, channel, b"K\x1b\\", true);
    assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"K\x1b\\"));
    core.lock().gates.entry(id).or_default().set_busy(true);
    core.output(&mut core.lock(), id, probe);
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    core.output(&mut core.lock(), id, b"\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
    core.detach(&viewer, Some(channel));
    while let Ok(frame) = frames.try_recv() {
        assert_ne!(frame[0], proto::INPUT, "detaching cannot bypass an earlier queued answer");
    }
    let held = core.lock().gates.get_mut(&id).unwrap().set_busy(false);
    assert_eq!(held, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[?62;22c");

    let channel = attach();
    while frames.try_recv().is_ok() {}
    core.lock().gates.entry(id).or_default().set_busy(true);
    core.output(&mut core.lock(), id, b"\x1b_Gi=33,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c\x1b[5n");
    core.detach(&viewer, Some(channel));
    while let Ok(frame) = frames.try_recv() {
        assert_ne!(frame[0], proto::INPUT, "the replies released on detach must stay in order");
    }
    let held = core.lock().gates.get_mut(&id).unwrap().set_busy(false);
    assert_eq!(held, b"\x1b[?62;22c\x1b[0n");
    timer.abort();
    let _ = timer.await;
    drop(core);
    remove_root(&root);
}

#[tokio::test]
async fn handover_carries_held_replies_and_answers_including_final_holder_output() {
    use crate::viewers::{AttachRequest, Display};
    let (core, root) = test_core();
    let (writer, frames) = mpsc::channel();
    let (bye, done) = mpsc::channel();
    let id = {
        let mut st = core.lock();
        let id =
            st.reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        st.screens.insert(id, Screen::new(80, 24, 1 << 20));
        st.holders.push(Link {
            writer,
            pid: 0,
            instance: "fake".into(),
            current: true,
            bye: bye.clone(),
            bye_rx: Some(done),
        });
        id
    };
    let viewer = Arc::new(crate::wire::Conn::default());
    let channel = core
        .attach(
            &viewer,
            id,
            AttachRequest {
                observe: false,
                resize_notifications: false,
                size_control: false,
                history: 0,
                size: (80, 24),
                display: Display::default(),
                resumed: false,
            },
        )
        .unwrap();
    while frames.try_recv().is_ok() {}
    core.lock().gates.entry(id).or_default().set_busy(true);
    core.output(&mut core.lock(), id, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    assert!(frames.try_recv().is_err());
    let last_output = core.clone();
    let holder = std::thread::spawn(move || {
        let goodbye = frames.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(goodbye[0], proto::GOODBYE);
        last_output.output(&mut last_output.lock(), id, b"\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
        bye.send(()).unwrap();
    });
    core.handover().await.unwrap();
    holder.join().unwrap();
    let successor = core;
    {
        let mut st = successor.lock();
        st.reg = read_state(&successor.paths.state.join("terminals.json")).unwrap();
        st.gates.clear();
        st.relays.clear();
        st.screens.clear();
    }
    let (writer, frames) = mpsc::channel();
    let (bye, _) = mpsc::channel();
    {
        let mut st = successor.lock();
        st.holders.push(Link { writer, pid: 0, instance: "fake".into(), current: true, bye, bye_rx: None });
        let welcome = proto::Welcome {
            version: proto::VERSION,
            instance: "fake".into(),
            pid: 0,
            build: crate::client::build_id(),
            login_session: None,
            draining: false,
            previous: "handover".into(),
            terminals: vec![proto::HeldTerminal {
                id,
                pid: 0,
                cols: 80,
                rows: 24,
                exit: None,
                raw_offset: 0,
                saved_offset: 0,
            }],
        };
        successor.adopt(&mut st, &welcome, HashMap::new());
        assert!(st.reg.replies.is_empty());
        assert!(st.reg.drafts.is_empty());
    }
    assert_eq!(
        frames.try_recv().unwrap(),
        proto::frame(proto::INPUT, id, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[?62;22c")
    );
    assert!(frames.try_recv().is_err(), "carried replies are delivered once");
    drop(successor);
    remove_root(&root);
}

#[tokio::test(start_paused = true)]
async fn plain_status_reply_precedes_the_rest_of_a_key_batch() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    let (core, root) = test_core();
    let (writer, frames) = mpsc::channel();
    let (bye, _) = mpsc::channel();
    let id = {
        let mut st = core.lock();
        let id =
            st.reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        st.screens.insert(id, Screen::new(80, 24, 1 << 20));
        st.holders.push(Link { writer, pid: 0, instance: "fake".into(), current: true, bye, bye_rx: None });
        id
    };
    {
        let names = ["x".into(), "z".into()];
        let typing = core.keys(id, &names);
        tokio::pin!(typing);
        poll_fn(|cx| {
            assert!(typing.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"x"));
        core.output(&mut core.lock(), id, b"\x1b[5n");
        typing.await.unwrap();
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\x1b[0n"));
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"z"));
    }
    drop(core);
    remove_root(&root);
}

#[tokio::test(start_paused = true)]
async fn keys_pressed_during_a_paste_follow_its_submit() {
    use crate::viewers::{AttachRequest, Display};
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    let (core, root) = test_core();
    let (writer, frames) = mpsc::channel();
    let (bye, _) = mpsc::channel();
    let id = {
        let mut st = core.lock();
        let id =
            st.reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        st.screens.insert(id, Screen::new(80, 24, 1 << 20));
        st.holders.push(Link { writer, pid: 0, instance: "fake".into(), current: true, bye, bye_rx: None });
        id
    };
    let person = Arc::new(crate::wire::Conn::default());
    let channel = core
        .attach(
            &person,
            id,
            AttachRequest {
                observe: false,
                resize_notifications: false,
                size_control: false,
                history: 0,
                size: (80, 24),
                display: Display::default(),
                resumed: false,
            },
        )
        .unwrap();
    // Ignore attach's resize frames. From here the fake holder sees only input.
    while frames.try_recv().is_ok() {}
    {
        let sending = core.send(id, "abc", false, None);
        tokio::pin!(sending);
        poll_fn(|cx| {
            assert!(sending.as_mut().poll(cx).is_pending(), "the paste must pause before submit");
            Poll::Ready(())
        })
        .await;
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"abc"));
        assert!(frames.try_recv().is_err());
        core.viewer_input(&person, channel, b"Z", false);
        assert!(frames.try_recv().is_err(), "the person's keys must stay held");
        tokio::time::advance(crate::input::PASTE_GAP).await;
        sending.await.unwrap();
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\r"));
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"Z"));
    }
    drop(core);
    remove_root(&root);
}

#[tokio::test]
async fn server_exit_flushes_even_when_background_tasks_still_own_core() {
    let (mut core, root) = test_core();
    core.flush_saved().await.unwrap();
    let (release, blocked) = mpsc::channel();
    Arc::get_mut(&mut core).unwrap().registry_writer = RegistryWriter::start(move |_| {
        blocked.recv_timeout(Duration::from_secs(5)).unwrap();
        Ok(())
    })
    .unwrap();
    let background_owner = core.clone();
    core.save(&core.lock());
    let finish = crate::server::finish(&core);
    tokio::pin!(finish);
    let waited = tokio::time::timeout(Duration::from_millis(10), &mut finish).await.is_err();
    release.send(()).unwrap();
    if waited {
        finish.await.unwrap();
    }
    drop(background_owner);
    remove_root(&root);
    assert!(waited, "serve returned before its queued snapshot finished");
}

#[tokio::test]
async fn server_stop_succeeds_even_when_the_registry_flush_times_out() {
    let (mut core, root) = test_core();
    core.flush_saved().await.unwrap();
    let (release, blocked) = mpsc::channel();
    let mut first = true;
    Arc::get_mut(&mut core).unwrap().registry_writer = RegistryWriter::start(move |_| {
        if first {
            first = false;
            blocked.recv_timeout(Duration::from_secs(15)).unwrap();
        }
        Ok(())
    })
    .unwrap();
    let call = crate::api::Call { core: &core, conn: None, peer: None, plain: None, can_wait: true };
    let started = Instant::now();
    let stop = crate::api::dispatch(&call, "server.stop", json!({})).await;
    release.send(()).unwrap();
    core.flush_saved().await.unwrap();
    drop(core);
    remove_root(&root);
    assert!(started.elapsed() >= Duration::from_secs(10), "stuck disks must still time out");
    assert_eq!(stop.unwrap()["stopped"], true);
}

#[tokio::test]
async fn a_wait_leaves_nothing_registered_however_it_ends() {
    let (core, root) = test_core();
    let spec = || crate::wait::WaitSpec { output: Some("never".into()), timeout: Duration::ZERO, after_turn: None };
    let new = || crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() };
    let (done, quiet) = {
        let mut st = core.lock();
        let done = st.reg.create(new(), now_ms()).unwrap();
        st.reg.finish(done, Some(0), None, "exited", now_ms());
        (done, st.reg.create(new(), now_ms()).unwrap())
    };
    // Neither sends anything afterwards that would clear a stale registration.
    assert_eq!(core.wait(done, spec(), None).await.reason, "exit");
    assert_eq!(core.wait(quiet, spec(), None).await.reason, "timeout");
    let left = {
        let st = core.lock();
        (st.events.subs.len(), st.output_watch.values().map(Vec::len).sum::<usize>())
    };
    drop(core);
    remove_root(&root);
    assert_eq!(left, (0, 0), "(event subscriptions, output watchers) left behind");
}

fn test_core() -> (Arc<Core>, PathBuf) {
    let root = std::env::temp_dir().join(format!("dgrn-persistence-{}", platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    (core, root)
}

#[tokio::test]
async fn label_and_kill_reply_with_the_record_observed_before_flushing() {
    for method in ["terminal.kill", "terminal.label"] {
        let (mut core, root) = test_core();
        core.flush_saved().await.unwrap();
        let (release, blocked) = mpsc::channel();
        Arc::get_mut(&mut core).unwrap().registry_writer = RegistryWriter::start(move |_| {
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        })
        .unwrap();
        let id = {
            let mut st = core.lock();
            let id = st
                .reg
                .create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, now_ms())
                .unwrap();
            st.reg.finish(id, Some(0), None, "exited", now_ms());
            core.save(&st);
            id
        };
        let reply = {
            let call = crate::api::Call { core: &core, conn: None, peer: None, plain: None, can_wait: true };
            let request =
                crate::api::dispatch(&call, method, json!({"terminal": crate::terminals::address(id), "labels": {}}));
            tokio::pin!(request);
            assert!(tokio::time::timeout(Duration::from_millis(10), &mut request).await.is_err());
            core.lock().reg.terminals.get_mut(&id).unwrap().turn = 1;
            // Label queued a second snapshot; kill reused the existing one.
            release.send(()).unwrap();
            let _ = release.send(());
            request.await.unwrap()
        };
        let captured = reply["turn"].clone();
        drop(core);
        remove_root(&root);
        assert_eq!(captured, 0, "{method} returned a turn observed after its barrier: {reply}");
    }
}

#[cfg(unix)]
#[test]
fn a_blocked_registry_write_does_not_hold_the_core_lock() {
    use std::os::unix::ffi::OsStrExt;
    let root = crate::test_tmp().join(format!("dgrn-save-lock-{}", platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !core.paths.state.join("terminals.json").exists() {
        assert!(Instant::now() < deadline, "startup registry was not written");
        std::thread::sleep(Duration::from_millis(1));
    }
    let tmp = core.paths.state.join("terminals.tmp");
    let name = std::ffi::CString::new(tmp.as_os_str().as_bytes()).unwrap();
    // Opening this temporary file for writing waits for a reader, like a stalled disk.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let (saved, done) = mpsc::channel();
    let saving = core.clone();
    let worker = std::thread::spawn(move || {
        saving.save(&saving.lock());
        saved.send(()).unwrap();
    });
    let returned = done.recv_timeout(Duration::from_millis(250)).is_ok();
    let unlocked = core.state.try_lock().is_ok();
    // Always release the blocked write, even when checking the old synchronous implementation.
    let reader = std::fs::File::open(&tmp).unwrap();
    worker.join().unwrap();
    drop(core);
    drop(reader);
    remove_root(&root);
    assert!(returned && unlocked, "saving to a stalled disk must leave output and input free to take the core lock");
}

#[tokio::test]
async fn a_prepared_restart_survives_sigterm_and_rejects_stop() {
    let root = std::env::temp_dir().join(format!("dgrn-restart-stop-{}", platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let call = crate::api::Call { core: &core, conn: None, peer: None, plain: None, can_wait: true };
    crate::api::dispatch(&call, "server.restart", serde_json::json!({})).await.unwrap();
    crate::restart::on_sigterm(&core);
    assert!(core.paths.state.join("restart-env.json").exists(), "SIGTERM keeps the explicit restart's note");
    let error = crate::api::dispatch(&call, "server.stop", serde_json::json!({})).await.unwrap_err();
    assert_eq!(error.kind, "unavailable");
    assert!(!core.lock().stopping, "a prepared handoff keeps its holders");
    crate::restart::discard(&core.paths);
    core.restart.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::api::dispatch(&call, "server.stop", serde_json::json!({})).await.unwrap();
    assert!(crate::restart::prepare(&core, None).is_err(), "a stop already in progress wins");
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn host_shutdown_is_lost_without_overriding_explicit_actions() {
    for (killed, stopping, shutdown, expected) in [
        (false, false, false, "exited"),
        (false, false, true, "host_shutdown"),
        (false, true, false, "server_stop"),
        (false, true, true, "server_stop"),
        (true, false, false, "killed"),
        (true, false, true, "killed"),
        (true, true, false, "killed"),
        (true, true, true, "killed"),
    ] {
        assert_eq!(finish_reason(killed, stopping, shutdown), expected);
    }
}

/// Holder threads can keep the core, and so its registry writer, alive a
/// moment after the test drops it: a last snapshot may still land.
fn remove_root(root: impl AsRef<std::path::Path>) {
    let start = Instant::now();
    loop {
        match std::fs::remove_dir_all(root.as_ref()) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if start.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => panic!("removing {}: {e}", root.as_ref().display()),
        }
    }
}

#[tokio::test]
async fn cancelled_stitch_restores_viewport_before_releasing_busy_gate() {
    let root = crate::test_tmp().join(format!("dgrn-stitch-cancel-{}", platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let (writer, rx) = mpsc::channel::<Vec<u8>>();
    let (bye, bye_rx) = mpsc::channel::<()>();
    let id = {
        let mut st = core.lock();
        st.holders.push(Link { writer, pid: 1, instance: "fake".into(), current: true, bye, bye_rx: Some(bye_rx) });
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["tui".into()], cols: 40, rows: 6, ..Default::default() },
                now_ms(),
            )
            .unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        st.screens.insert(id, Screen::new(40, 6, core.history_bytes()));
        st.relays.insert(id, Relay::default());
        id
    };

    let render = |top: usize| -> Vec<u8> {
        let mut out = String::from("\x1b[H\x1b[2J");
        for row in 0..6 {
            if row > 0 {
                out.push_str("\r\n");
            }
            out.push_str(&format!("line {:03}", top + row + 1));
        }
        out.into_bytes()
    };
    // Enter alt screen + SGR mouse wheel mode and draw bottom page (lines 45..=50).
    let mut init = b"\x1b[?1049h\x1b[?1000h\x1b[?1006h".to_vec();
    init.extend_from_slice(&render(44));
    core.output(&mut core.lock(), id, &init);

    let (scrolled_up_tx, scrolled_up_rx) = tokio::sync::oneshot::channel();
    let c2 = core.clone();
    let tui = std::thread::spawn(move || {
        let mut top = 44usize;
        let mut sent_up = Some(scrolled_up_tx);
        let mut saw_restore_while_stitching = false;
        while let Ok(frame) = rx.recv() {
            if frame.len() < 9 || frame[0] != proto::INPUT {
                continue;
            }
            let data = String::from_utf8_lossy(&frame[9..]);
            let ups = data.matches("\x1b[<64;").count();
            let downs = data.matches("\x1b[<65;").count();
            if ups > 0 {
                top = top.saturating_sub(ups);
                c2.output(&mut c2.lock(), id, &render(top));
                if top < 44
                    && let Some(tx) = sent_up.take()
                {
                    let _ = tx.send(());
                }
            }
            if downs > 0 {
                let prev = top;
                top = (top + downs).min(44);
                if top != prev {
                    if top == 44 && c2.lock().stitching.contains(&id) {
                        saw_restore_while_stitching = true;
                    }
                    c2.output(&mut c2.lock(), id, &render(top));
                }
            }
        }
        saw_restore_while_stitching
    });

    // Start stitch, then drop its future as soon as upward scrolling has moved the viewport.
    {
        let stitch = core.stitch(id, 40);
        tokio::pin!(stitch);
        let mut up = scrolled_up_rx;
        tokio::select! {
            _ = &mut stitch => panic!("stitch finished before cancellation"),
            _ = &mut up => {},
        }
    }

    // The background local task must restore the bottom page before clearing st.stitching and gate.busy.
    let deadline = Instant::now() + Duration::from_secs(5);
    while core.lock().stitching.contains(&id) {
        assert!(Instant::now() < deadline, "cancelled stitch never finished cleanup");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let bottom = core.lock().screens[&id].screen_rows().join("\n");
    assert!(bottom.contains("line 050"), "viewport must be restored to bottom page: {bottom}");
    assert_eq!(core.lock().gates.entry(id).or_default().viewer(b"ok", true), b"ok");

    // Close the fake link channel and verify restoration happened while stitching was still active.
    core.lock().holders.clear();
    assert!(tui.join().unwrap(), "viewport restoration must complete before stitching releases");
    drop(core);
    remove_root(&root);
}

// TEST target for runtime.rs[record_finish] (a finished terminal stops its history writer thread)
#[tokio::test]
async fn a_finished_terminal_closes_its_history_so_its_writer_thread_ends() {
    let (core, root) = test_core();
    let kept = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, now_ms())
            .unwrap();
        assert!(core.history(&mut st, id, true).is_some());
        assert!(st.histories.contains_key(&id), "a live terminal keeps its history open");
        core.record_finish(&mut st, id, Exit { code: Some(0), signal: None }, "exited");
        st.histories.contains_key(&id)
    };
    drop(core);
    remove_root(&root);
    assert!(!kept, "a finished terminal must not keep an idle writer thread");
}

// TEST target for runtime/histories.rs[close_unused]
#[tokio::test]
async fn a_finished_terminals_history_stays_open_only_while_its_counts_are_asked() {
    let (core, root) = test_core();
    let kept = {
        let mut st = core.lock();
        let mut terminal = |finished: bool| {
            let argv = vec!["sh".into()];
            let id = st.reg.create(crate::terminals::NewTerminal { argv, ..Default::default() }, now_ms()).unwrap();
            if finished {
                st.reg.finish(id, Some(0), None, "exited", now_ms());
            }
            id
        };
        let (live, idle, asked) = (terminal(false), terminal(true), terminal(true));
        for id in [live, idle, asked] {
            assert!(core.history(&mut st, id, true).is_some());
        }
        let history = st.histories[&asked].clone();
        history.metrics().ask(&history, 5, Duration::from_secs(5));
        super::histories::close_unused(&mut st);
        [live, idle, asked].map(|id| st.histories.contains_key(&id))
    };
    drop(core);
    remove_root(&root);
    assert_eq!(kept, [true, false, true], "(live, finished and never asked, finished and asked)");
}

// TEST target for runtime.rs[record_finish] (a terminal with no screen, not adopted after a restart, drops the
// checkpoint an older run left)
#[tokio::test]
async fn a_terminal_that_ends_without_a_screen_drops_the_checkpoint_an_older_run_left() {
    let (core, root) = test_core();
    let left = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, now_ms())
            .unwrap();
        let file = core.history_dir(id).join(crate::history::ckpt::FILE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"left by the last run").unwrap();
        assert!(!st.taps.contains_key(&id));
        core.record_finish(&mut st, id, Exit { code: Some(0), signal: None }, "exited");
        file.exists()
    };
    drop(core);
    remove_root(&root);
    assert!(!left, "a checkpoint of a screen that is gone must not stay");
}
