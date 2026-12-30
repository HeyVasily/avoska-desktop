#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use avoska_desktop::autostart::Login;
use avoska_desktop::events::Watcher;
use avoska_desktop::local::{self, Local};
use avoska_desktop::locate::Locator;
use avoska_desktop::shell::{self, Instance};
use avoska_desktop::state::Shared;
use avoska_desktop::ui::{self, Ui};
use avoska_desktop::worker::{self, Command};
use std::error::Error;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;

const USAGE: &str = "\
Usage: avoska-desktop [options]

  --hidden                 start in the tray
  --syncthing-home <dir>   directory with Syncthing's config.xml (AVOSKA_SYNCTHING_HOME)
  --instance <name>        run separately from other instances (AVOSKA_INSTANCE)
  --help                   show this text";

#[derive(Default)]
struct Options {
    hidden: bool,
    help: bool,
    syncthing_home: Option<PathBuf>,
    instance: Option<String>,
    #[cfg(feature = "e2e-hooks")]
    send: Option<String>,
}

fn options() -> Result<Options, String> {
    let mut options = Options {
        syncthing_home: std::env::var_os("AVOSKA_SYNCTHING_HOME").map(PathBuf::from),
        instance: std::env::var("AVOSKA_INSTANCE").ok(),
        ..Default::default()
    };
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{} needs a value", arg.display()));
        let text = |value: std::ffi::OsString| value.to_string_lossy().into_owned();
        match arg.to_str() {
            Some("--hidden") => options.hidden = true,
            Some("--help") => options.help = true,
            Some("--syncthing-home") => options.syncthing_home = Some(value()?.into()),
            Some("--instance") => options.instance = Some(text(value()?)),
            #[cfg(feature = "e2e-hooks")]
            Some("--e2e-send") => options.send = Some(text(value()?)),
            _ => return Err(format!("unknown option {}", arg.display())),
        }
    }
    Ok(options)
}

fn main() -> Result<(), Box<dyn Error>> {
    let options = match options() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    if options.help {
        println!("{USAGE}");
        return Ok(());
    }
    let app_name = shell::app_name(options.instance.as_deref());
    #[cfg(feature = "e2e-hooks")]
    if let Some(command) = &options.send {
        return Ok(shell::send(&app_name, command)?);
    }
    let listener = match shell::single_instance(&app_name)? {
        Instance::First(listener) => listener,
        Instance::Second => return Ok(()),
    };

    let shared = Arc::new(Shared::new(Local::load(local::path(&app_name))));
    let (command_tx, command_rx) = mpsc::channel();
    let (files_tx, files_rx) = mpsc::channel();
    let (ctl_tx, ctl_rx) = mpsc::channel();
    let ui = Ui::new(shared.clone(), command_tx.clone(), files_tx, ctl_tx)?;
    // The program can have been moved since.
    command_tx.send(Command::UpdateAutostart)?;

    let notify = Box::new(|notice| ui::post(|ui| ui.on_notice(notice)));
    let login =
        Login { syncthing_home: options.syncthing_home.clone(), instance: options.instance };
    let watcher =
        Watcher::new(shared.clone(), Locator::new(options.syncthing_home), ctl_rx, notify);
    thread::Builder::new().name("st-events".into()).spawn(|| watcher.run())?;
    let reply = |reply| ui::post(|ui| ui.on_reply(reply));
    let files = shared.clone();
    thread::Builder::new()
        .name("st-files".into())
        .spawn(move || worker::run_files(files, files_rx, reply))?;
    thread::Builder::new()
        .name("st-config".into())
        .spawn(move || worker::run(shared, &login, command_rx, reply))?;
    thread::Builder::new().name("instance".into()).spawn(|| {
        shell::serve(listener, |command| match command {
            shell::SHOW => ui::post(|ui| ui.show()),
            #[cfg(feature = "e2e-hooks")]
            shell::CLOSE => ui::post(|ui| {
                use slint::ComponentHandle;
                ui.window.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
            }),
            _ => {}
        });
    })?;

    if options.hidden {
        // About four minutes: the login of a slow computer takes long.
        ui.start_hidden([1, 2, 4, 8].into_iter().chain(std::iter::repeat_n(15, 15)));
    } else {
        ui.tray_ready();
        ui.show();
    }
    // The loop has to go on while the window is hidden, whatever the tray icon does.
    slint::run_event_loop_until_quit()?;
    // The other threads can be blocked in a read; there is nothing to save.
    std::process::exit(0);
}
