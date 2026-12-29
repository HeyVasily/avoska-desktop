//! Keeps the first window inside the screen when its usual size does not fit.

use super::{AppWindow, Ui};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::monitor::MonitorHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize};
use std::cell::Cell;

/// In pixels of the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// The window moved and cut to the area, but never smaller than `min`.
fn fitted(window: Rect, area: Rect, min: (i32, i32)) -> Rect {
    let width = window.width.min(area.width).max(min.0);
    let height = window.height.min(area.height).max(min.1);
    Rect {
        x: window.x.min(area.x + area.width - width).max(area.x),
        y: window.y.min(area.y + area.height - height).max(area.y),
        width,
        height,
    }
}

/// The part of the screen for windows. Windows is asked for it without the taskbar. macOS itself
/// fits a new window between its bars. On X11 it is the whole screen, because winit tells no more.
fn area(screen: &MonitorHandle) -> Rect {
    let (at, size) = (screen.position(), screen.size());
    #[cfg(windows)]
    if (at.x, at.y) == (0, 0)
        && let Some(area) = work_area_of_primary_screen()
    {
        return area;
    }
    Rect { x: at.x, y: at.y, width: size.width as i32, height: size.height as i32 }
}

#[cfg(windows)]
fn work_area_of_primary_screen() -> Option<Rect> {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(action: u32, size: u32, data: *mut [i32; 4], change: u32) -> i32;
    }
    const SPI_GETWORKAREA: u32 = 0x30;
    let mut edges = [0; 4];
    // SAFETY: this action writes a RECT, which is four 32-bit integers, and nothing else.
    let done = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut edges, 0) } != 0;
    let [x, y, right, bottom] = edges;
    done.then_some(Rect { x, y, width: right - x, height: bottom - y })
}

impl Ui {
    /// Corrects the window once, when it is drawn for the first time: Slint does not know the
    /// screen before, and on X11 the frame is there only then. On Wayland the compositor decides.
    pub fn fit_first_window(&self) {
        let window = self.window.as_weak();
        let done = Cell::new(false);
        self.window.window().on_winit_window_event(move |_, event| {
            if matches!(event, WindowEvent::RedrawRequested)
                && !done.replace(true)
                && let Some(window) = window.upgrade()
            {
                fit(&window);
            }
            EventResult::Propagate
        });
    }
}

fn fit(window: &AppWindow) {
    let scale = window.window().scale_factor();
    let min = [window.get_smallest_width(), window.get_smallest_height()]
        .map(|length| (length * scale).ceil() as i32);
    let found = window.window().with_winit_window(|native| {
        let screen = native.current_monitor().filter(|_| !super::is_wayland(native))?;
        let (inner, outer) = (native.inner_size(), native.outer_size());
        let at = native.outer_position().ok()?;
        let old = Rect { x: at.x, y: at.y, width: outer.width as i32, height: outer.height as i32 };
        let frame = (old.width - inner.width as i32, old.height - inner.height as i32);
        Some((old, fitted(old, area(&screen), (min[0] + frame.0, min[1] + frame.1)), frame))
    });
    let Some((old, new, frame)) = found.flatten() else { return };
    if (new.width, new.height) != (old.width, old.height) {
        let (width, height) = (new.width - frame.0, new.height - frame.1);
        window.window().set_size(PhysicalSize::new(width as u32, height as u32));
    }
    if (new.x, new.y) != (old.x, old.y) {
        window.window().set_position(PhysicalPosition::new(new.x, new.y));
    }
}

#[cfg(test)]
mod tests {
    use super::{Rect, fitted};

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect { x, y, width, height }
    }

    #[test]
    fn the_window_is_moved_and_cut_only_as_far_as_needed() {
        let min = (816, 599);
        for (window, area, expected) in [
            // It fits.
            (rect(100, 50, 1136, 759), rect(0, 0, 1920, 1040), rect(100, 50, 1136, 759)),
            // The screen of the Windows machines in CI, with a taskbar of 40.
            (rect(104, 104, 1136, 759), rect(0, 0, 1024, 728), rect(0, 0, 1024, 728)),
            // Only moved, on a second screen with a bar at the top.
            (rect(2200, 500, 1136, 759), rect(1920, 30, 1280, 1000), rect(2064, 271, 1136, 759)),
            // Smaller than the smallest window: its beginning stays in view.
            (rect(50, 50, 1136, 759), rect(0, 0, 640, 480), rect(0, 0, 816, 599)),
        ] {
            assert_eq!(fitted(window, area, min), expected);
        }
    }
}
