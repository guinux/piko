//! The session interface that publishes the available updates.
//!
//! `piko-updates` serves it on the session bus, as the user, so it needs no polkit. It checks
//! for updates against its own copies of the repository databases, and never changes the
//! system's. A desktop component, such as a panel applet, reads the result here, and needs no
//! package database and no knowledge of `pacman.conf`.
//!
//! One object, [`PATH`], serves [`INTERFACE`]. D-Bus activation starts the program when a
//! client reads a property, and the program then answers from the last check. It exits after a
//! minute with nothing to show, so a client takes the name leaving the bus as no change. Each
//! property sends the standard `PropertiesChanged` signal.
//!
//! As for the system service, a name here is part of the interface: a change to one is a new
//! version number, and an addition is not a change.

use zbus::proxy;

/// The well-known name the program owns on the session bus.
pub const BUS_NAME: &str = "org.manjaro.Piko.Updates1";

/// The path of the object that serves [`INTERFACE`].
pub const PATH: &str = "/org/manjaro/Piko/Updates1";

/// The interface of the object at [`PATH`].
pub const INTERFACE: &str = "org.manjaro.Piko.Updates1";

/// The unit of the program, in the systemd manager of the user.
pub const SERVICE: &str = "piko-updates.service";

/// The unit that starts a check after login and every day. The program checks on its own only
/// while the user has it enabled.
pub const CHECK_TIMER: &str = "piko-updates-check.timer";

/// The identifier of the notification the program sends to GNOME Shell, in the name of the
/// graphical frontend, which can withdraw it.
pub const NOTIFICATION: &str = "updates";

/// The application ID of the graphical frontend, `piko-gui`: the name it owns on the session
/// bus, and the name of its desktop file. The program starts it, and sends its notifications in
/// its name.
pub const FRONTEND: &str = "org.manjaro.Piko";

/// The action of the graphical frontend that shows its window and the available updates. A click
/// on the icon or on the notification starts it.
pub const SHOW_UPDATES: &str = "show-updates";

/// One available update: the package name, the installed version and the available one.
pub type UpdateEntry = (String, String, String);

/// The client proxy of [`INTERFACE`].
#[proxy(
    interface = "org.manjaro.Piko.Updates1",
    default_service = "org.manjaro.Piko.Updates1",
    default_path = "/org/manjaro/Piko/Updates1"
)]
pub trait Updates {
    /// Starts a check, and answers at once. `Checked` says when it ends. With a check already
    /// running, it starts no second one.
    ///
    /// With `metered` false, a check over a metered connection downloads nothing: it compares
    /// the installed packages with what the last check downloaded.
    fn check(&self, metered: bool) -> zbus::Result<()>;

    /// `Check`, for a client whose window shows the result: no icon appears, and no notification is
    /// sent. An icon that shows already gets the new count, and a notification whose count is no
    /// longer true is removed. When `Check` is called too while the check runs, its result is
    /// shown as usual.
    ///
    /// A `piko-updates` that an upgrade of piko replaced can still run, and not know this method:
    /// it answers `org.freedesktop.DBus.Error.UnknownMethod`.
    fn check_quietly(&self, metered: bool) -> zbus::Result<()>;

    /// How many updates are available, apart from those `IgnorePkg` and `IgnoreGroup` hold back.
    #[zbus(property)]
    fn count(&self) -> zbus::Result<u32>;

    /// The updates `Count` counts, in name order.
    #[zbus(property)]
    fn updates(&self) -> zbus::Result<Vec<UpdateEntry>>;

    /// When the repositories were last checked, in seconds since the Unix epoch. 0: never.
    #[zbus(property)]
    fn checked_at(&self) -> zbus::Result<i64>;

    /// Whether a check runs.
    #[zbus(property)]
    fn checking(&self) -> zbus::Result<bool>;

    /// A check ended, and the properties hold its result. `complete` is false when a
    /// repository could not be checked: updates from it can be missing.
    #[zbus(signal)]
    fn checked(&self, complete: bool) -> zbus::Result<()>;
}
