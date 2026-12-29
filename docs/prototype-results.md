# Results of the prototype

Measured on 2026-12-29 at commit `7a73d02` with Slint 1.19.1 and Syncthing 2.2.0, in the
[Measure run 52435181481](https://github.com/HeyVasily/avoska-desktop/actions/runs/52435181481).

## Measurements

Processor time is in percent of one core. Each value is from one run.

| | Linux X11 | Linux Wayland | Windows | macOS |
| --- | --- | --- | --- | --- |
| Idle, window open: processor | 0.000 % | 0.008 % | 0.000 % | pending |
| Idle, window open: memory | 24.0 MB | 24.1 MB | 13.4 MB | pending |
| Idle, in the tray: processor | 0.008 % | 0.008 % | 0.000 % | pending |
| Idle, in the tray: memory | 24.0 MB | 21.4 MB | 6.4 MB | pending |
| During sync, window open: processor | 0.100 % | 0.100 % | 0.104 % | pending |
| During sync, window open: memory | 24.3 MB | 24.6 MB | 14.0 MB | pending |
| During sync, in the tray: processor | 0.017 % | 0.017 % | 0.013 % | pending |
| During sync, in the tray: memory | 24.4 MB | 22.0 MB | 9.3 MB | pending |
| Closed and opened 20 times: memory in the tray, 2nd and 20th time | 23.9, 24.1 MB | 21.4, 21.5 MB | not measured | not measured |

The folder with 200 000 files in one directory:

| | Linux X11 | Linux Wayland | Windows | macOS | X11, 3840x2160 | Wayland, 3840x2160 |
| --- | --- | --- | --- | --- | --- | --- |
| Answer of Syncthing | 837 ms | 822 ms | 800 ms | pending | 842 ms | pending |
| Time of the application until the rows are there | 13 ms | 13 ms | 41 ms | pending | 12 ms | pending |
| Longest delay of the window while loading | 7.7 ms | 0.8 ms | 32 ms | pending | 9.1 ms | pending |
| Longest wheel step of 300 | 1.1 ms | 1.3 ms | 32 ms | pending | 3.8 ms | pending |
| Longest step with End, Home and Page Down | 1.2 ms | 1.3 ms | 31 ms | pending | 6.3 ms | pending |
| Memory at the end | 57.3 MB | 64.2 MB | 36.0 MB | pending | 83.5 MB | pending |

Pending values are missing in this run: its macOS job did not start, and the Wayland test at
3840x2160 stopped before it measured.

## Method

- GitHub runners with 4 processors: Ubuntu 24.04 (Xvfb with Openbox, and headless labwc) and Windows
  Server 2022. The application draws with the processor, without a graphics card.
- Idle: two folders and one connected device. After 30 s of rest, 120 s are measured. The limits of
  the test are 0.1 % and 50 MB.
- During sync: random data arrives at up to 512 KiB/s. There is no limit for this case.
- Big folder: 200 000 empty files in one directory, and as many in 2000 directories. The limits are
  100 ms for 99 % of the steps and 250 ms for every step. The delays are the answer times of the
  user interface thread, not of the picture on a screen. The memory is that of a build with a test
  interface; the 50 MB do not apply here.
- Memory is the proportional set size on Linux and the private working set on Windows, so systems
  cannot be compared by it. The timer on Windows has steps of about 16 ms.

## Findings about Slint

- There is no tree widget and no accessible role for a tree row. The tree is a `ListView` with a model
  of its own.
- Accessibility, through AccessKit:
  - As a list item, a row that can be checked and selected has no check state on Windows. By the source
    of AccessKit it has no name on macOS. The rows therefore have the role of a checkbox. With it, name
    and check state are available on Linux, Windows and macOS; the
    [Checks run 52438902795](https://github.com/HeyVasily/avoska-desktop/actions/runs/52438902795)
    confirms it. The rows are then not announced as items of a list.
  - On Linux it is not exposed that a row can be expanded, nor whether it is.
  - There is no mixed check state. "Partly selected" is in the description of the row.
- On Linux the idle application wakes up about twice per second. The wake-ups come from a thread pool
  that the tray icon uses, and there are as many with the window open as in the tray.

## Not covered

- GNOME and KDE. The tests use a small tray host of their own.
- Screen readers. Only the accessibility interfaces of the systems were read.
- Real hardware: graphics cards, high-resolution screens, touchpads, laptops on battery.
- The tray icon on macOS and Windows: that it exists is checked, but not a click, its menu or Quit.
  Neither are a notification that is displayed and the system dialog for a folder.

## Conclusion

Pending.
