//! The event thread against a real Syncthing.

mod common;

use avoska_desktop::client::Client;
use avoska_desktop::events::{Ctl, Notice, Watcher};
use avoska_desktop::locate::Locator;
use avoska_desktop::state::{Conn, FolderState, Shared};
use avoska_desktop::worker::{self, Command, Reply};
use common::{Syncthing, wait_for};
use serde_json::json;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

struct Running {
    shared: Arc<Shared>,
    ctl: mpsc::Sender<Ctl>,
    notices: Arc<Mutex<Vec<Notice>>>,
    thread: JoinHandle<()>,
}

fn watch(syncthing: &Syncthing) -> Running {
    let shared = Arc::new(Shared::default());
    let (ctl, ctl_rx) = mpsc::channel();
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = notices.clone();
    let notify = Box::new(move |notice| sink.lock().unwrap().push(notice));
    let locator = Locator::new(Some(syncthing.home()));
    let watcher = Watcher::new(shared.clone(), locator, ctl_rx, notify);
    let thread = std::thread::spawn(|| watcher.run());
    Running { shared, ctl, notices, thread }
}

impl Running {
    fn wait_conn(&self, conn: Conn) {
        wait_for(&format!("{conn:?}"), || self.shared.state().conn == conn);
    }

    fn wait_folder(&self, state: FolderState) {
        wait_for(&format!("{state:?}"), || {
            self.shared.state().folders.get("f").is_some_and(|folder| folder.state() == state)
        });
    }

    fn failures(&self) -> usize {
        let notices = self.notices.lock().unwrap();
        notices.iter().filter(|notice| matches!(notice, Notice::Failed { .. })).count()
    }
}

#[test]
fn follows_start_changes_and_restart() {
    let mut syncthing = Syncthing::stopped();
    let running = watch(&syncthing);
    running.wait_conn(Conn::NotRunning);
    syncthing.run();
    running.ctl.send(Ctl::RetryNow).unwrap();
    running.wait_conn(Conn::Connected);

    syncthing.write("a.txt", "text");
    syncthing.add_folder(&[]);
    running.wait_folder(FolderState::Idle);

    // Without its marker the folder stops with an error, and that is reported once.
    let marker = syncthing.folder_path().join(".stfolder");
    std::fs::remove_dir_all(&marker).unwrap();
    for _ in 0..2 {
        syncthing.request("POST", "/rest/db/scan?folder=f", json!(null));
    }
    running.wait_folder(FolderState::Error);
    assert_eq!(running.failures(), 1);
    std::fs::create_dir(&marker).unwrap();
    syncthing.scan();
    running.wait_folder(FolderState::Idle);

    syncthing.stop();
    running.wait_conn(Conn::NotRunning);
    syncthing.run();
    running.ctl.send(Ctl::RetryNow).unwrap();
    running.wait_conn(Conn::Connected);
    running.wait_folder(FolderState::Idle);

    // Nothing asks for window updates while the window is hidden.
    let changed = |notice: &Notice| matches!(notice, Notice::Changed);
    assert!(!running.notices.lock().unwrap().iter().any(changed));

    running.ctl.send(Ctl::Quit).unwrap();
    syncthing.stop();
    running.thread.join().unwrap();
}

#[test]
fn pause_all_and_resume() {
    let (one, _two) = Syncthing::pair();
    let running = watch(&one);
    running.shared.set_visible(true);
    running.wait_conn(Conn::Connected);
    let (commands, commands_rx) = mpsc::channel();
    let (replies, replies_rx) = mpsc::channel();
    let shared = running.shared.clone();
    std::thread::spawn(move || {
        worker::run(shared, "test", commands_rx, |reply| replies.send(reply).unwrap());
    });
    for paused in [true, false] {
        commands.send(Command::PauseAll(paused)).unwrap();
        assert!(matches!(replies_rx.recv().unwrap(), Reply::Done(Ok(()))));
        wait_for("the paused state", || running.shared.state().tray().paused == paused);
        let config = one.client().config().unwrap();
        let own = one.id();
        let others = config.devices.iter().filter(|device| device.device_id != own);
        assert!(others.into_iter().all(|device| device.paused == paused));
    }
    assert!(running.notices.lock().unwrap().iter().any(|n| matches!(n, Notice::Changed)));
}

#[test]
fn browsing_a_paused_folder_fails_without_breaking_the_connection() {
    let syncthing = Syncthing::start();
    syncthing.add_folder(&[]);
    syncthing.request("PATCH", "/rest/config/folders/f", json!({ "paused": true }));
    let running = watch(&syncthing);
    running.wait_conn(Conn::Connected);
    running.wait_folder(FolderState::Paused);
    let client: Client = running.shared.client().unwrap();
    assert!(!client.browse("f", "").unwrap_err().is_disconnect());
}
