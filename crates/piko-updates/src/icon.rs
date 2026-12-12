//! The icon in the panel, served as `org.kde.StatusNotifierItem`.
//!
//! Each icon has a bus connection of its own. A panel removes an icon when its name leaves the
//! bus, and the protocol has no other way to remove one: closing the connection hides it, and
//! the published updates stay on the connection of the program.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;

use zbus::object_server::SignalEmitter;
use zbus::{ObjectPath, interface};

use crate::i18n::tr;
use crate::menu::Menu;
use crate::program::Event;

/// The name a panel owns to take icons.
pub(crate) const WATCHER: &str = "org.kde.StatusNotifierWatcher";
/// The path of the watcher object.
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// The path of the icon object, where every panel looks for it.
const ITEM_PATH: &str = "/StatusNotifierItem";
/// The path of the menu object.
const MENU_PATH: &str = "/MenuBar";

/// The icon, which the graphical frontend installs in the icon theme.
const ICON: &str = "org.manjaro.Piko-updates-symbolic";

/// An image: its width, its height, and its ARGB32 pixels in network byte order.
type Image = (i32, i32, Vec<u8>);

/// The text a panel shows over the icon: an icon name, an image, a title and a text.
type ToolTip = (String, Vec<Image>, String, String);

/// The icon object.
struct Item {
    /// How many updates are available.
    count: u32,
    /// The token the panel gave for the next click, with which a window takes the focus under
    /// Wayland.
    token: Option<String>,
    events: Sender<Event>,
}

impl Item {
    /// What the icon says.
    fn text(&self) -> String {
        tr!("updates-count", count = self.count)
    }
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    /// A click: shows the updates.
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.events.send(Event::Open(self.token.take()));
    }

    /// A middle click does nothing.
    fn secondary_activate(&self, _x: i32, _y: i32) {}

    /// A panel shows `Menu` itself.
    fn context_menu(&self, _x: i32, _y: i32) {}

    /// The wheel does nothing.
    fn scroll(&self, _delta: i32, _orientation: String) {}

    /// The token for the click that follows.
    fn provide_xdg_activation_token(&mut self, token: String) {
        self.token = Some(token);
    }

    /// What kind of program the icon is for.
    #[zbus(property)]
    fn category(&self) -> &str {
        "SystemServices"
    }

    /// The name of the icon, the same in every session.
    #[zbus(property)]
    fn id(&self) -> &str {
        "piko-updates"
    }

    /// The name of the program.
    #[zbus(property, name = "Title")]
    fn program(&self) -> &str {
        "piko"
    }

    /// The icon is gone when there is nothing to say, so one that shows is always active.
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    /// The icon has no window.
    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    /// The icon in the icon theme.
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ICON
    }

    /// Where a panel finds icons the icon theme does not have.
    #[zbus(property)]
    fn icon_theme_path(&self) -> &str {
        ""
    }

    /// The icon as images, which `IconName` replaces.
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Image> {
        Vec::new()
    }

    /// The icon over the icon.
    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    /// The icon of the `NeedsAttention` status, which this icon never has.
    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    /// The text over the icon.
    #[zbus(property)]
    fn tool_tip(&self) -> ToolTip {
        (String::new(), Vec::new(), self.text(), String::new())
    }

    /// Whether a click shows the menu. It shows the updates.
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    /// The path of the menu.
    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    /// The text over the icon changed.
    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// The icon, shown in the panel until [`Icon::close`].
#[derive(Debug)]
pub(crate) struct Icon {
    connection: zbus::Connection,
    count: u32,
}

impl Icon {
    /// Shows an icon for `count` updates, on a connection that `builder` makes. `events` gets
    /// what the user does with it.
    pub(crate) async fn show(
        builder: zbus::connection::Builder<'_>,
        count: u32,
        events: &Sender<Event>,
    ) -> zbus::Result<Self> {
        /// The number of each icon of this process, which its bus name ends with.
        static NUMBER: AtomicU32 = AtomicU32::new(1);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let name = format!("org.kde.StatusNotifierItem-{}-{number}", std::process::id());
        let connection = builder
            .serve_at(ITEM_PATH, Item { count, token: None, events: events.clone() })
            .serve_at(MENU_PATH, Menu::new(events.clone()))
            .name(name.clone())
            .build()
            .await?;
        connection
            .call_method(
                Some(WATCHER),
                WATCHER_PATH,
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &name,
            )
            .await?;
        Ok(Self { connection, count })
    }

    /// Says that `count` updates are available.
    pub(crate) async fn update(&mut self, count: u32) -> zbus::Result<()> {
        if self.count == count {
            return Ok(());
        }
        self.count = count;
        let item = self.connection.object_server().interface::<_, Item>(ITEM_PATH).await?;
        item.get_mut().await.count = count;
        Item::new_tool_tip(item.signal_emitter()).await
    }

    /// Removes the icon from the panel.
    pub(crate) async fn close(self) -> zbus::Result<()> {
        self.connection.close().await
    }
}
