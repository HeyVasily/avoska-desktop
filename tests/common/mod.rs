//! An isolated Syncthing: a temporary home, loopback addresses only, everything that talks to
//! other hosts switched off.
#![allow(dead_code)] // Each test file uses its own part of this module.

use avoska_desktop::client::{Client, Endpoint, Session};
use avoska_desktop::locate::{Located, Locator};
use avoska_desktop::worker::FolderRef;
use serde_json::{Value, json};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub struct Syncthing {
    pub dir: tempfile::TempDir,
    pub listen: String,
    child: Option<Child>,
}

/// `SYNCTHING_BIN`, or what `tools/get_syncthing.py` has unpacked.
fn binary() -> PathBuf {
    if let Some(path) = std::env::var_os("SYNCTHING_BIN") {
        return path.into();
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let pinned = std::fs::read_to_string(root.join("tools/syncthing-version.json")).unwrap();
    let version: Value = serde_json::from_str(&pinned).unwrap();
    let name = format!("syncthing{}", std::env::consts::EXE_SUFFIX);
    let path = root.join("target/syncthing").join(version["version"].as_str().unwrap()).join(name);
    assert!(path.is_file(), "run tools/get_syncthing.py or set SYNCTHING_BIN");
    path
}

/// Without the variables of Syncthing: they win over its options and its configuration, for
/// example `STGUIADDRESS` over the loopback address.
fn syncthing_command() -> Command {
    let mut command = Command::new(binary());
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().to_uppercase().starts_with("ST") {
            command.env_remove(name);
        }
    }
    command
}

/// Not one that the system would choose: it gives those to any connection, also in the time until
/// Syncthing listens and while an instance is stopped. The ports are below those. Each process of
/// the tests begins at another one, far from the next process, and takes none twice.
fn free_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let first = 10_000 + std::process::id() % 22_000 * 997 % 22_000;
    loop {
        let port = u16::try_from(first + NEXT.fetch_add(1, Ordering::Relaxed)).unwrap();
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn replace_all(xml: &mut String, tag: &str, value: &str) {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut from = 0;
    while let Some(start) = xml[from..].find(&open).map(|at| from + at + open.len()) {
        let end = start + xml[start..].find(&close).unwrap();
        xml.replace_range(start..end, value);
        from = start + value.len();
    }
    assert!(from > 0, "config.xml has no {tag}");
}

impl Syncthing {
    pub fn start() -> Self {
        let mut syncthing = Self::stopped();
        syncthing.run();
        syncthing
    }

    /// A configured instance that does not run yet.
    pub fn stopped() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let generated = syncthing_command()
            .args(["generate", "--no-port-probing", "--home"])
            .arg(&home)
            .output()
            .unwrap();
        assert!(generated.status.success());
        let config = home.join("config.xml");
        let mut xml = std::fs::read_to_string(&config).unwrap();
        let listen = format!("tcp://127.0.0.1:{}", free_port());
        replace_all(&mut xml, "listenAddress", &listen);
        for tag in [
            "globalAnnounceEnabled",
            "localAnnounceEnabled",
            "relaysEnabled",
            "natEnabled",
            "crashReportingEnabled",
            "startBrowser",
        ] {
            replace_all(&mut xml, tag, "false");
        }
        replace_all(&mut xml, "urAccepted", "-1");
        replace_all(&mut xml, "autoUpgradeIntervalH", "0");
        let gui = format!("<address>127.0.0.1:{}</address>", free_port());
        assert!(xml.contains("<address>127.0.0.1:8384</address>"));
        let xml = xml.replace("<address>127.0.0.1:8384</address>", &gui);
        std::fs::write(config, xml).unwrap();
        Self { dir, listen, child: None }
    }

    pub fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    pub fn run(&mut self) {
        self.run_with(&[]);
    }

    pub fn run_with(&mut self, env: &[(&str, std::ffi::OsString)]) {
        let mut command = syncthing_command();
        command
            .args(["serve", "--no-browser", "--no-restart", "--no-upgrade", "--home"])
            .arg(self.home())
            // Only the inner process, without the monitor: there is one process to stop.
            .env("STMONITORED", "yes")
            .envs(env.iter().cloned())
            .stdout(std::fs::File::create(self.log()).unwrap())
            .stderr(Stdio::null());
        let client = self.client();
        let child = self.child.insert(command.spawn().unwrap());
        let mut exit = None;
        wait_for("Syncthing to start", || {
            exit = child.try_wait().unwrap();
            exit.is_some() || client.system_status().is_ok()
        });
        if let Some(status) = exit {
            panic!("Syncthing: {status}\n{}", std::fs::read_to_string(self.log()).unwrap());
        }
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("syncthing.log")
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    pub fn endpoint(&self) -> Endpoint {
        match Locator::new(Some(self.home())).locate() {
            Located::Found(endpoint) => endpoint,
            other => panic!("{other:?}"),
        }
    }

    pub fn client(&self) -> Client {
        Client::new(&self.endpoint())
    }

    pub fn session(&self) -> Session {
        Session { client: self.client(), own_id: self.id() }
    }

    pub fn folder_ref(&self, id: &str) -> FolderRef {
        let folders = self.client().config().unwrap().folders;
        let path = folders.into_iter().find(|it| it.id == id).unwrap().path;
        FolderRef { syncthing: self.id(), id: id.into(), path }
    }

    fn key(&self) -> String {
        let xml = std::fs::read_to_string(self.home().join("config.xml")).unwrap();
        let start = xml.find("<apikey>").unwrap() + "<apikey>".len();
        xml[start..start + xml[start..].find('<').unwrap()].to_owned()
    }

    /// Requests of the tests themselves that the application does not have.
    pub fn request(&self, method: &str, path: &str, body: Value) -> Value {
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", self.endpoint().addr))
            .header("X-API-Key", self.key())
            .body(body.to_string())
            .unwrap();
        // A scan of a folder with an error answers 500, which some tests ask for.
        let config = ureq::Agent::config_builder().http_status_as_error(false).build();
        let mut answer = ureq::Agent::new_with_config(config).run(request).unwrap();
        let text = answer.body_mut().read_to_string().unwrap();
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    pub fn folder_path(&self) -> PathBuf {
        self.dir.path().join("files")
    }

    pub fn write(&self, name: &str, text: &str) {
        let path = self.folder_path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    pub fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.folder_path().join(name)).ok()
    }

    /// Adds the folder `f` with the files written so far.
    pub fn add_folder(&self, devices: &[&str]) {
        self.add_folder_of_type("sendreceive", devices);
    }

    pub fn add_folder_of_type(&self, kind: &str, devices: &[&str]) {
        std::fs::create_dir_all(self.folder_path()).unwrap();
        let devices: Vec<Value> = devices.iter().map(|id| json!({ "deviceID": id })).collect();
        let folder = json!({
            "id": "f", "label": "Files", "path": self.folder_path(), "type": kind,
            "fsWatcherEnabled": false, "rescanIntervalS": 86400, "devices": devices,
        });
        self.request("POST", "/rest/config/folders", folder);
        self.wait_idle();
    }

    pub fn scan(&self) {
        self.request("POST", "/rest/db/scan?folder=f", Value::Null);
        self.wait_idle();
    }

    /// A folder is also idle before its first scan, so that has to be over too.
    pub fn wait_idle(&self) {
        wait_until(
            "a scanned and idle folder",
            || {
                (
                    self.was_scanned(),
                    self.client().folder_status("f").map(|it| (it.state, it.error)),
                )
            },
            |(scanned, status)| *scanned && status.as_ref().is_ok_and(|it| it.0 == "idle"),
        );
    }

    fn was_scanned(&self) -> bool {
        let agent = ureq::Agent::new_with_defaults();
        let url = format!("http://{}/rest/stats/folder", self.endpoint().addr);
        let mut answer = agent.get(url).header("X-API-Key", self.key()).call().unwrap();
        let text = answer.body_mut().read_to_string().unwrap();
        let stats: Value = serde_json::from_str(&text).unwrap();
        // The zero time of Go stands for never.
        stats["f"]["lastScan"].as_str().is_some_and(|time| !time.starts_with("0001-"))
    }

    /// The own ID of an instance that does not run.
    pub fn configured_id(&self) -> String {
        let xml = std::fs::read_to_string(self.home().join("config.xml")).unwrap();
        let start = xml.find("<device id=\"").unwrap() + "<device id=\"".len();
        xml[start..start + xml[start..].find('"').unwrap()].to_owned()
    }

    pub fn id(&self) -> String {
        self.client().system_status().unwrap().my_id
    }

    /// Two connected instances that share the folder `f`.
    pub fn pair() -> (Self, Self) {
        Self::connected(true)
    }

    /// Two connected instances, which share the folder `f` or nothing. The folder comes before the
    /// connection: a new one afterwards makes the devices talk again while the test runs.
    pub fn connected(shares: bool) -> (Self, Self) {
        let (one, two) = (Self::start(), Self::start());
        let (id_one, id_two) = (one.id(), two.id());
        for (here, id, address) in [(&one, &id_two, &two.listen), (&two, &id_one, &one.listen)] {
            let device = json!({ "deviceID": id, "name": "other", "addresses": [address] });
            here.request("POST", "/rest/config/devices", device);
        }
        if shares {
            one.add_folder(&[&id_two]);
            two.add_folder(&[&id_one]);
        }
        wait_for("a connection", || {
            let connections = one.client().connections().unwrap().connections;
            connections.get(&id_two).is_some_and(|connection| connection.connected)
        });
        (one, two)
    }
}

impl Drop for Syncthing {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn wait_for(what: &str, done: impl FnMut() -> bool) {
    wait_until(what, done, |done| *done);
}

/// Waits until `done` accepts what `look` returns, and says at a timeout what that was.
pub fn wait_until<T: std::fmt::Debug>(
    what: &str,
    mut look: impl FnMut() -> T,
    done: impl Fn(&T) -> bool,
) {
    let started = Instant::now();
    loop {
        let seen = look();
        if done(&seen) {
            return;
        }
        let is_late = started.elapsed() > Duration::from_secs(60);
        assert!(!is_late, "timeout: waiting for {what}, last seen {seen:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}
