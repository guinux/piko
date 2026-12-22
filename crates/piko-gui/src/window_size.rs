//! The size of the main window, kept from one run to the next.
//!
//! `$XDG_STATE_HOME/piko/window` holds it: a state, not a preference, so losing it costs nothing.
//! It is a key file rather than a GSettings key, because a schema must be compiled on the system,
//! and an application with a missing schema aborts.
//!
//! GTK keeps the default size of a window equal to the size the user gave it, and leaves it alone
//! while the window is maximized. So the default size and the maximized state say all there is to
//! restore. A position is not kept: Wayland gives none.

use std::path::{Path, PathBuf};

use piko_db::{Limit, fs_util};
use relm4::adw;
use relm4::gtk::glib;
use relm4::gtk::prelude::*;

/// The group of the key file, and its keys.
const GROUP: &str = "window";
const WIDTH: &str = "width";
const HEIGHT: &str = "height";
const MAXIMIZED: &str = "maximized";

/// The most bytes read of the file, which holds four short lines.
const MAX_BYTES: u64 = 4096;

/// The least and the most a side can be, in pixels. A value outside comes from a damaged file.
const SIDES: std::ops::RangeInclusive<i32> = 1..=32_767;

/// What a window restores.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Size {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) maximized: bool,
}

impl Default for Size {
    fn default() -> Self {
        Self { width: 1280, height: 800, maximized: false }
    }
}

/// The size the last run left, or the default one when there is none that can be read.
pub(crate) fn restore() -> Size {
    read(&path()).unwrap_or_default()
}

/// Keeps the size of `window` for the next run.
///
/// Called before the window hides or goes, because a hidden window is no longer maximized. A size
/// that cannot be written is lost, and nobody is told: the next window has another size, and
/// nothing else changes.
pub(crate) fn save(window: &adw::ApplicationWindow) {
    let (width, height) = window.default_size();
    let _ = write(&path(), Size { width, height, maximized: window.is_maximized() });
}

fn path() -> PathBuf {
    glib::user_state_dir().join("piko").join("window")
}

fn read(path: &Path) -> Option<Size> {
    // The error is dropped, so the name of the limit is never shown.
    let contents = fs_util::read_capped(path, Limit::PacmanConf, MAX_BYTES).ok()?;
    let file = glib::KeyFile::new();
    file.load_from_data(std::str::from_utf8(&contents).ok()?, glib::KeyFileFlags::NONE).ok()?;
    let side = |key: &str| file.integer(GROUP, key).ok().filter(|side| SIDES.contains(side));
    Some(Size {
        width: side(WIDTH)?,
        height: side(HEIGHT)?,
        maximized: file.boolean(GROUP, MAXIMIZED).unwrap_or(false),
    })
}

/// Writes `size` to `path`, whole or not at all: GLib renames a temporary file over it.
fn write(path: &Path, size: Size) -> Result<(), glib::Error> {
    let file = glib::KeyFile::new();
    file.set_integer(GROUP, WIDTH, size.width);
    file.set_integer(GROUP, HEIGHT, size.height);
    file.set_boolean(GROUP, MAXIMIZED, size.maximized);
    if let Some(directory) = path.parent() {
        // A directory that cannot be created makes the write below fail.
        let _ = std::fs::create_dir_all(directory);
    }
    glib::file_set_contents(path, file.to_data().as_bytes())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let unique = format!("piko-gui-{name}-{}", std::process::id());
        std::env::temp_dir().join(unique).join("piko").join("window")
    }

    #[test]
    fn a_size_is_read_back_as_it_was_written() {
        let path = scratch("size");
        assert_eq!(read(&path), None, "no file yet");
        for maximized in [true, false] {
            let size = Size { width: 1000, height: 700, maximized };
            write(&path, size).unwrap();
            assert_eq!(read(&path), Some(size));
        }
        std::fs::remove_dir_all(path.ancestors().nth(2).unwrap()).unwrap();
    }

    /// A damaged file gives no size, so the window opens at its default one.
    #[test]
    fn a_damaged_file_gives_no_size() {
        let path = scratch("damaged");
        write(&path, Size::default()).unwrap();
        let long = format!("[window]\nwidth=900\nheight=700\n#{}\n", "x".repeat(5000));
        for contents in [
            "",
            "width=900",
            "[window]\nwidth=900\n",
            "[window]\nwidth=0\nheight=700\n",
            "[window]\nwidth=900\nheight=-1\n",
            "[window]\nwidth=99999\nheight=700\n",
            "[window]\nwidth=wide\nheight=700\n",
            long.as_str(),
        ] {
            glib::file_set_contents(&path, contents.as_bytes()).unwrap();
            assert_eq!(read(&path), None, "{contents}");
        }
        std::fs::remove_dir_all(path.ancestors().nth(2).unwrap()).unwrap();
    }
}
