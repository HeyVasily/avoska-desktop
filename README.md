# Avoska Desktop

Alternative desktop client for [Syncthing](https://syncthing.net/), written in Rust with
[Slint](https://slint.dev/).

This is a prototype. It has no installer, and Syncthing has to be installed and running already.

## What it does

- Shows the folders, the devices and their sync state, in a window and in the tray.
- Shows the files of a folder as a tree with checkboxes. An unchecked item stops syncing on this
  computer: it stays on the disk and on the other devices. If it is deleted elsewhere meanwhile,
  checking it again brings it back, under its own name or as a conflict copy. If it is changed on a
  device with Syncthing 1.x, checking it again also keeps the old content as a conflict copy.
- Pauses and resumes syncing, adds folders, reports folder errors with a notification, and can
  start at login.

The checkboxes are kept in one marked block at the end of the folder's `.stignore`. Your own lines
are never changed, and they win over the checkboxes. If you add lines after the block, the
application says so, and Apply moves the block back to the end. The application changes nothing in
your folders itself: it talks to Syncthing over its local REST API. It only looks whether the
folder has an ignore file that Syncthing did not report.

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
another device. That device runs the same version as this one and then the last 1.x, both on loopback
addresses only, and the files on the two sides are compared. `tools/sync_pair.py` has the two devices
for new checks, `tools/sync_checks.py` the checks with the window. `tools/rest_checks.py` has checks
without a window of what the application expects from Syncthing; `--session none` runs only them.

On Linux the checks with a window run in their own X11 and Wayland sessions;
`tools/ci_linux_packages.sh` lists the packages. On Windows and macOS they take over the desktop and
the clipboard, so run them on a disposable machine. A check that the machine does not allow is
reported as BLOCKED, and the run fails unless `ACCEPTED_BLOCKS` in `tools/e2e.py` names it with a
reason.

`--suite measure` measures processor time, memory and a folder with 200 000 files. It has its own
workflow, because the files take Syncthing a long time; the label `measure` starts it for a pull
request, and `measure-4k` only its part on a 3840x2160 screen on Linux. The
[results](docs/prototype-results.md) are in the repository.

## License

[MPL-2.0](LICENSE), the same license as Syncthing.

Slint is used under its
[Royalty-free license 2.0](https://github.com/slint-ui/slint/blob/v1.19.1/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md);
About in the application shows the attribution that it asks for. Some test tools are adapted from
[rust-desktop-comparison](https://github.com/HeyVasily/rust-desktop-comparison) under the
[MIT license](LICENSES/MIT-rust-desktop-comparison.txt).
