//! The menu of the icon, served as `com.canonical.dbusmenu`.
//!
//! A panel reads the layout and draws the menu itself. The menu never changes, so no signal
//! announces a new layout. Some panels show the menu for every click on the icon, so its first
//! item does what a click does.

use std::collections::HashMap;
use std::sync::mpsc::Sender;

use zbus::{OwnedVariant, Structure, Variant, interface};

use crate::i18n::tr;
use crate::program::Event;

/// The identifier of the menu itself, whose children are the items.
const ROOT: i32 = 0;
/// The item that shows the updates in the graphical frontend.
const SHOW: i32 = 1;
/// The item that starts a check.
const CHECK: i32 = 2;
/// The item that hides the icon.
const HIDE: i32 = 3;
/// The items, in the order of the menu.
const ITEMS: [i32; 3] = [SHOW, CHECK, HIDE];

/// The revision of the layout, which never changes.
const REVISION: u32 = 1;

type Properties = HashMap<&'static str, OwnedVariant>;

/// A node of the layout: its identifier, its properties and its children.
type Layout = (i32, Properties, Vec<OwnedVariant>);

pub(crate) struct Menu {
    events: Sender<Event>,
}

impl Menu {
    /// A menu that sends what the user chooses to `events`.
    pub(crate) fn new(events: Sender<Event>) -> Self {
        Self { events }
    }

    /// Does what the event `kind` of the item `id` asks for, and says whether the item exists.
    fn act(&self, id: i32, kind: &str) -> bool {
        let event = match id {
            SHOW => Event::Open(None),
            // The user asks for it now, so a metered connection does not stop it.
            CHECK => Event::Check { metered: true, quiet: false },
            HIDE => Event::Hide,
            ROOT => return true,
            _ => return false,
        };
        // A panel also sends `hovered`, `opened` and `closed`.
        if kind == "clicked" {
            let _ = self.events.send(event);
        }
        true
    }
}

/// The properties of the node `id` that `names` asks for, or every one when `names` is empty.
/// `None` when there is no such node.
fn properties(id: i32, names: &[String]) -> Option<Properties> {
    let (name, value) = match id {
        ROOT => ("children-display", "submenu".to_owned()),
        SHOW => ("label", tr!("updates-menu-show")),
        CHECK => ("label", tr!("updates-menu-check")),
        HIDE => ("label", tr!("updates-menu-hide")),
        _ => return None,
    };
    // An underscore in a label marks the access key of the item.
    let value = if id == ROOT { value } else { value.replace('_', "__") };
    let asked = names.is_empty() || names.iter().any(|each| each == name);
    let value = asked.then(|| Variant::from(value).try_into_owned().ok()).flatten();
    Some(value.map(|value| (name, value)).into_iter().collect())
}

/// The layout below the node `parent`, `depth` levels deep, or whole when `depth` is negative.
fn layout(parent: i32, depth: i32, names: &[String]) -> Option<Layout> {
    let own = properties(parent, names)?;
    let mut children = Vec::new();
    if parent == ROOT && depth != 0 {
        for id in ITEMS {
            let node = (id, properties(id, names)?, Vec::<OwnedVariant>::new());
            children.extend(Variant::from(Structure::from(node)).try_into_owned().ok());
        }
    }
    Some((parent, own, children))
}

fn unknown(id: i32) -> zbus::fdo::Error {
    zbus::fdo::Error::InvalidArgs(format!("the menu has no item {id}"))
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    /// The layout below `parent_id`, and its revision.
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> zbus::fdo::Result<(u32, Layout)> {
        let layout = layout(parent_id, recursion_depth, &property_names);
        layout.map(|layout| (REVISION, layout)).ok_or_else(|| unknown(parent_id))
    }

    /// The properties of each item of `ids`, or of every item when `ids` is empty.
    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, Properties)> {
        let ids = if ids.is_empty() { ITEMS.to_vec() } else { ids };
        ids.into_iter()
            .filter_map(|id| properties(id, &property_names).map(|properties| (id, properties)))
            .collect()
    }

    /// One property of one item.
    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedVariant> {
        let mut properties = properties(id, &[]).ok_or_else(|| unknown(id))?;
        properties.remove(name.as_str()).ok_or_else(|| {
            zbus::fdo::Error::InvalidArgs(format!("item {id} has no property {name:?}"))
        })
    }

    /// The user did something with an item.
    fn event(
        &self,
        id: i32,
        event_id: String,
        _data: OwnedVariant,
        _timestamp: u32,
    ) -> zbus::fdo::Result<()> {
        if self.act(id, &event_id) { Ok(()) } else { Err(unknown(id)) }
    }

    /// Several events at once. The answer lists the items that do not exist.
    fn event_group(&self, events: Vec<(i32, String, OwnedVariant, u32)>) -> Vec<i32> {
        events
            .into_iter()
            .filter(|(id, kind, ..)| !self.act(*id, kind))
            .map(|(id, ..)| id)
            .collect()
    }

    /// The menu is about to show. It needs no update.
    fn about_to_show(&self, id: i32) -> zbus::fdo::Result<bool> {
        if properties(id, &[]).is_some() { Ok(false) } else { Err(unknown(id)) }
    }

    /// Several menus are about to show: those to update, and the items that do not exist.
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        let unknown = ids.into_iter().filter(|id| properties(*id, &[]).is_none()).collect();
        (Vec::new(), unknown)
    }

    /// The version of the protocol.
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    /// The state of the menu: `normal`, or `notice` to ask for attention.
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    /// The direction of the text.
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    /// Where a panel finds icons the icon theme does not have.
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn label(properties: &Properties) -> String {
        properties.get("label").unwrap().try_clone().unwrap().try_into().unwrap()
    }

    #[test]
    fn the_layout_lists_the_items_below_the_root() {
        let (id, root, children) = layout(ROOT, -1, &[]).unwrap();
        assert_eq!(id, ROOT);
        assert!(root.contains_key("children-display"));
        assert_eq!(children.len(), ITEMS.len());
        assert!(layout(ROOT, 0, &[]).unwrap().2.is_empty());
        assert!(layout(9, -1, &[]).is_none());
        assert_eq!(label(&properties(SHOW, &[]).unwrap()), "Show the updates");
        assert!(properties(SHOW, &["enabled".to_owned()]).unwrap().is_empty());
    }

    #[test]
    fn the_first_item_of_the_menu_does_what_a_click_does() {
        let (_, _, children) = layout(ROOT, -1, &[]).unwrap();
        let first: Structure<'_> =
            children.first().unwrap().try_clone().unwrap().try_into().unwrap();
        let id: i32 = first.fields().first().unwrap().try_clone().unwrap().try_into().unwrap();
        let (events, received) = mpsc::channel();
        assert!(Menu::new(events).act(id, "clicked"));
        assert!(matches!(received.try_recv(), Ok(Event::Open(None))));
    }

    #[test]
    fn only_a_click_acts_and_an_unknown_item_is_named() {
        let (events, received) = mpsc::channel();
        let menu = Menu::new(events);
        assert!(menu.act(HIDE, "hovered"));
        assert!(received.try_recv().is_err());
        assert!(menu.act(HIDE, "clicked"));
        assert!(matches!(received.try_recv(), Ok(Event::Hide)));
        assert!(menu.act(CHECK, "clicked"));
        assert!(matches!(received.try_recv(), Ok(Event::Check { metered: true, quiet: false })));
        assert!(!menu.act(9, "clicked"));
    }
}
