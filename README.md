# Avoska Desktop

Alternative desktop client for [Syncthing](https://syncthing.net/), written in Rust with
[Slint](https://slint.dev/).

This is a prototype. It has no installer, and Syncthing 1.20 or newer has to be installed and
running already.

## What it does

- Shows in one table which folder is shared with which device and how far it is synced: the folders
  are the rows, the other devices the columns. A second tab has the devices. The tray shows the
  state of everything.
- Shows the files of a folder as a tree with checkboxes. An unchecked item stops syncing on this
  computer: it stays on the disk and on the other devices. If it is changed or deleted on either
  side meanwhile, checking it again can leave a conflict copy or bring back a deleted file.
- Connects devices, your own or somebody else's: by the device ID, by the QR code of this computer
  that the other side scans, or from the list of devices in the local network. The other side needs
  only Syncthing. A device that wants to connect appears in the inbox, with a notification once in a
  run, and nothing is accepted without you: compare the whole ID, because any device can use any
  name.
- Declines a request for now, so that the device can ask again, or permanently: then it stays in the
  list of the declined ones, from which it can still be accepted. Removes devices; the files stay on
  both sides. The name and the owner of a device can be changed in its dialog.
- Pauses and resumes syncing, adds folders, reports folder errors with a notification, and can start
  at login. Resuming starts only what was paused here: a device that you have paused in Syncthing
  stays paused.

Folders are shared with devices in Syncthing's own interface.

The window is in English or Russian and light or dark, as the system is. The arrow keys go through
the table and its header, Enter opens the folder or the device, and Escape closes it again.

The checkboxes are kept in one marked block at the end of the folder's `.stignore`. Your own lines
are never changed, and they win over the checkboxes. If you add lines after the block, the
application says so, and Apply moves the block back to the end. The application changes nothing in
your folders itself: it talks to Syncthing over its local REST API. It only looks whether the
folder has an ignore file that Syncthing did not report.

Which devices were paused here, and whose they are if you have said so, is kept in `state.json` in
the configuration directory of the user, such as `~/.config/avoska-desktop`. The names of the owners
are nowhere else, so other devices do not learn them. Everything else is in Syncthing.

Closing the window leaves the application in the tray. On a desktop without a tray, such as GNOME
without an extension, the window is minimized instead. Starting the application again always shows
the window.

## Use

```sh
avoska-desktop [options]
```

| Option | Meaning |
| --- | --- |
| `--hidden` | start in the tray |
| `--syncthing-home <dir>` | directory with Syncthing's `config.xml`; also `AVOSKA_SYNCTHING_HOME` |
| `--instance <name>` | run separately from other instances; also `AVOSKA_INSTANCE` |

Without `--syncthing-home` the usual directories of Syncthing are searched. A Syncthing on another
computer, or with HTTPS for its web interface, is not supported.

`AVOSKA_LANGUAGE` chooses the language instead of the system, `en` or `ru`.
`AVOSKA_STATE_LOG=1` prints every change of state as a line of JSON, without names, paths or keys.

## Build

Needs the stable Rust toolchain, 1.95 or newer. On Debian and Ubuntu also:

```sh
sudo apt-get install libfontconfig1-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev \
    libxcb1-dev libwayland-dev pkg-config
```

```sh
cargo build --release --locked
```

## Test

The tests start their own Syncthing in temporary directories and never use an installed one.

```sh
python3 tools/get_syncthing.py    # the pinned versions of Syncthing, into target/
cargo test --locked
```

The end-to-end tests need two builds, `psutil` and `Pillow`:

```sh
cargo build --release --locked
SLINT_EMIT_DEBUG_INFO=1 cargo build --release --locked --features e2e-hooks,slint/mcp --target-dir target/e2e
python3 tools/e2e.py --suite checks
```

Some of them prove that a folder controlled through the window syncs with an unmodified Syncthing on
another device, and that the two find together when one of them asks. That device runs the same
version as this one and then the last 1.x, both on loopback addresses only, and the files on the two
sides are compared. `tools/sync_pair.py` has the two devices for new checks, `tools/sync_checks.py`
and `tools/connect_checks.py` the checks with the window. `tools/rest_checks.py` has checks without
a window of what the application expects from Syncthing; `--session none` runs only them.

On Linux the checks with a window run in their own X11 and Wayland sessions;
`tools/ci_linux_packages.sh` lists the packages. On Windows and macOS they take over the desktop and
the clipboard, so run them on a disposable machine. A check that the machine does not allow is
reported as BLOCKED, and the run fails unless `ACCEPTED_BLOCKS` in `tools/e2e.py` names it with a
reason.

Every pull request runs all of this on Linux and Windows. GitHub often has no
machine for macOS, so it has its own run, up to four times a day and only after a change in `master`;
`gh workflow run checks.yml --ref BRANCH` starts one by hand.

`--suite measure` measures processor time, memory and a folder with 200 000 files. It has its own
workflow, because the files take Syncthing a long time; the label `measure` starts it for a pull
request, and `measure-4k` only its part on a 3840x2160 screen on Linux. The
[results](docs/prototype-results.md) are in the repository.

## License

[MPL-2.0](LICENSE), the same license as Syncthing.

Slint is used under its
[Royalty-free license 2.0](https://github.com/slint-ui/slint/blob/v1.19.1/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md);
Settings in the application show the attribution that it asks for. Some test tools are adapted from
[rust-desktop-comparison](https://github.com/HeyVasily/rust-desktop-comparison) under the
[MIT license](LICENSES/MIT-rust-desktop-comparison.txt).
