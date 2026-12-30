//! Desktop integration: single instance, tray host, notifications and the start at login.

use interprocess::local_socket::{
    GenericNamespaced, Listener, ListenerOptions, Stream, prelude::*,
};
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};

/// Asks the running instance to show its window.
pub const SHOW: &str = "show";
/// Test hook: closes the window as the window manager would.
#[cfg(feature = "e2e-hooks")]
pub const CLOSE: &str = "close";

/// The name of this application, or of a separate test instance.
pub fn app_name(instance: Option<&str>) -> String {
    match instance {
        Some(instance) => format!("avoska-desktop-{instance}"),
        None => "avoska-desktop".into(),
    }
}

pub enum Instance {
    First(Listener),
    /// Another instance got the command.
    Second,
}

fn socket_name(app_name: &str) -> String {
    // Sockets of different users must not meet: their names share one namespace.
    let mut user = std::hash::DefaultHasher::new();
    std::env::home_dir().hash(&mut user);
    format!("{app_name}-{:016x}.sock", user.finish())
}

pub fn send(app_name: &str, command: &str) -> io::Result<()> {
    let name = socket_name(app_name);
    let mut stream = Stream::connect(name.to_ns_name::<GenericNamespaced>()?)?;
    stream.write_all(command.as_bytes())?;
    stream.write_all(b"\n")
}

pub fn single_instance(app_name: &str) -> io::Result<Instance> {
    if send(app_name, SHOW).is_ok() {
        return Ok(Instance::Second);
    }
    let name = socket_name(app_name);
    let options = ListenerOptions::new().name(name.to_ns_name::<GenericNamespaced>()?);
    // Nobody answered, so a socket file that is still there was left by a crash.
    options.try_overwrite(true).create_sync().map(Instance::First)
}

/// Calls `on_command` for every command from another instance.
pub fn serve(listener: Listener, on_command: impl Fn(&str)) {
    for stream in listener.incoming().flatten() {
        let mut line = String::new();
        if BufReader::new(stream.take(64)).read_line(&mut line).is_ok() {
            on_command(line.trim_end());
        }
    }
}

/// Whether an icon in the tray would be visible. Slint does not report that its icon could not
/// be registered, so this checks the same two conditions as its tray library.
#[cfg(target_os = "linux")]
pub fn tray_host_present() -> bool {
    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    let check = || -> zbus::Result<bool> {
        let bus = session_bus()?;
        let dbus = "org.freedesktop.DBus";
        let owned = bus.call_method(
            Some(dbus),
            "/org/freedesktop/DBus",
            Some(dbus),
            "NameHasOwner",
            &WATCHER,
        )?;
        if !owned.body().deserialize::<bool>()? {
            return Ok(false);
        }
        let reply = bus.call_method(
            Some(WATCHER),
            "/StatusNotifierWatcher",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(WATCHER, "IsStatusNotifierHostRegistered"),
        )?;
        let value = reply.body().deserialize::<zbus::zvariant::OwnedValue>()?;
        Ok(bool::try_from(value)?)
    };
    check().unwrap_or(false)
}

#[cfg(not(target_os = "linux"))]
pub fn tray_host_present() -> bool {
    true
}

/// Opened for one use and dropped, so that no bus thread stays around.
#[cfg(target_os = "linux")]
fn session_bus() -> zbus::Result<zbus::blocking::Connection> {
    zbus::blocking::connection::Builder::session()?
        .method_timeout(std::time::Duration::from_millis(500))
        .build()
}

/// Sends from a thread of its own: a desktop that does not answer must not hold up the caller.
pub fn notify(title: String, text: String) {
    let send = move || {
        if let Err(error) = send_notification(&title, &text) {
            eprintln!("notification failed: {error}");
        }
    };
    if let Err(error) = std::thread::Builder::new().name("notify".into()).spawn(send) {
        eprintln!("notification failed: {error}");
    }
}

#[cfg(target_os = "linux")]
fn send_notification(title: &str, text: &str) -> zbus::Result<()> {
    use std::collections::HashMap;
    use zbus::zvariant::Value;
    let service = "org.freedesktop.Notifications";
    // The body can contain simple markup.
    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let actions: [&str; 0] = [];
    let hints = HashMap::from([("desktop-entry", Value::from("avoska-desktop"))]);
    let body = ("Avoska", 0u32, "", title, text.as_str(), &actions[..], hints, -1i32);
    session_bus()?
        .call_method(
            Some(service),
            "/org/freedesktop/Notifications",
            Some(service),
            "Notify",
            &body,
        )
        .map(drop)
}

#[cfg(not(target_os = "linux"))]
fn send_notification(title: &str, text: &str) -> Result<(), notify_rust::error::Error> {
    // Without this the library asks AppleScript for an application named "use_default", which
    // can open a dialog. Finder is what it falls back to. Only the first call has an effect.
    #[cfg(target_os = "macos")]
    let _ = notify_rust::set_application("com.apple.Finder");
    notify_rust::Notification::new().summary(title).body(text).show().map(drop)
}

/// The text of a menu entry. The systems take one of these characters for the mark of a shortcut,
/// unless it is doubled.
pub fn menu_text(text: &str) -> String {
    let mark = if cfg!(target_os = "linux") {
        "_"
    } else if cfg!(target_os = "windows") {
        "&"
    } else {
        return text.to_owned();
    };
    text.replace(mark, &mark.repeat(2))
}

#[cfg(target_os = "linux")]
pub use crate::autostart::{autostart, set_autostart, update_autostart};

#[cfg(not(target_os = "linux"))]
mod registered {
    fn entry(app_name: &str) -> Result<auto_launch::AutoLaunch, String> {
        let path = std::env::current_exe().map_err(|error| error.to_string())?;
        auto_launch::AutoLaunchBuilder::new()
            .set_app_name(app_name)
            .set_app_path(&path.to_string_lossy())
            .set_args(&["--hidden"])
            .set_macos_launch_mode(auto_launch::MacOSLaunchMode::LaunchAgent)
            .set_windows_enable_mode(auto_launch::WindowsEnableMode::CurrentUser)
            .build()
            .map_err(|error| error.to_string())
    }

    /// Whether the application starts at login. On Windows this looks also at the switch of the Task
    /// Manager.
    pub fn autostart(app_name: &str) -> Result<bool, String> {
        entry(app_name)?.is_enabled().map_err(|error| error.to_string())
    }

    pub fn set_autostart(app_name: &str, on: bool) -> Result<(), String> {
        let entry = entry(app_name)?;
        let done = if on { entry.enable() } else { entry.disable() };
        done.map_err(|error| error.to_string())
    }

    /// Writes the entry again, because the program may have been moved. One that is off stays off.
    pub fn update_autostart(app_name: &str) -> Result<(), String> {
        if autostart(app_name)? { set_autostart(app_name, true) } else { Ok(()) }
    }
}
#[cfg(not(target_os = "linux"))]
pub use registered::{autostart, set_autostart, update_autostart};
