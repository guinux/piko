//! The notification of the desktops other than GNOME, through `org.freedesktop.Notifications`.
//!
//! The server tells a click to the sender, and starts nothing itself, so the program stays until
//! the notification is closed. Each notification has a thread that follows its signals.
//!
//! An identifier means something only to the server that gave it, and a new server counts from 1
//! again. So each call after the first goes to the unique name of that server, never to the
//! well-known name: a notification of another program cannot be closed by mistake.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::mpsc::Sender;

use zbus::export::futures_core::Stream;
use zbus::message::Type;
use zbus::names::OwnedUniqueName;
use zbus::{MatchRule, MessageStream, Variant};

use crate::desktop::FRONTEND;
use crate::i18n::tr;
use crate::program::Event;

/// The name of the notification server, and of its interface.
pub(crate) const SERVER: &str = "org.freedesktop.Notifications";
/// The path of its object.
pub(crate) const SERVER_PATH: &str = "/org/freedesktop/Notifications";

/// The action a click on the notification itself invokes.
const DEFAULT: &str = "default";

/// A notification the server has.
#[derive(Debug)]
pub(crate) struct Popup {
    server: OwnedUniqueName,
    id: u32,
    /// The server can still tell a click. Once the time of the notification is over it cannot, but
    /// the notification may stay in the list of the desktop.
    open: bool,
}

impl Popup {
    /// Says that `count` updates are available. `events` gets a click, then the end of the
    /// notification.
    ///
    /// Returns `None` when the session has no notification server, and none can be started.
    ///
    /// # Errors
    ///
    /// When the server does not start, or refuses the notification.
    pub(crate) async fn show(
        connection: &zbus::Connection,
        count: u32,
        events: &Sender<Event>,
    ) -> zbus::Result<Option<Self>> {
        let bus = zbus::fdo::DBusProxy::new(connection).await?;
        // Asked for first: the bus refuses to start a server that has no activation file, also when
        // it runs. Some servers run only once a first notification is sent.
        if !bus.name_has_owner(SERVER.try_into()?).await? {
            match bus.start_service_by_name(SERVER.try_into()?, 0).await {
                Ok(_) => {}
                Err(zbus::fdo::Error::ServiceUnknown(_)) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        }
        let server = bus.get_name_owner(SERVER.try_into()?).await?;
        // Followed before the notification is sent, so no click is missed.
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(server.as_str())
            .path(SERVER_PATH)
            .interface(SERVER)
            .build()?;
        let signals = MessageStream::for_match_rule(rule, connection, None).await?;
        // A new one each time: a server may change a notification of its list without showing it
        // over the windows again.
        let replaces = 0_u32;
        let actions = [DEFAULT.to_owned(), tr!("updates-menu-show")];
        let hints: HashMap<&str, Variant<'_>> =
            HashMap::from([("desktop-entry", Variant::from(FRONTEND))]);
        // The server chooses how long it shows.
        let timeout = -1_i32;
        let reply = connection
            .call_method(
                Some(server.as_str()),
                SERVER_PATH,
                Some(SERVER),
                "Notify",
                &(
                    "piko",
                    replaces,
                    FRONTEND,
                    tr!("updates-count", count = count),
                    "",
                    actions.as_slice(),
                    hints,
                    timeout,
                ),
            )
            .await?;
        let id = reply.body().deserialize()?;
        let events = events.clone();
        std::thread::Builder::new()
            .name("piko-popup".to_owned())
            .spawn(move || zbus::block_on(follow(signals, id, events)))?;
        Ok(Some(Self { server, id, open: true }))
    }

    /// Whether the server can still tell a click.
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// The server closed the notification `id`, which can be an earlier one.
    pub(crate) fn closed(&mut self, id: u32) {
        if self.id == id {
            self.open = false;
        }
    }

    /// Removes the notification, also from the list of the desktop.
    pub(crate) async fn withdraw(self, connection: &zbus::Connection) {
        // The server answers with an error when the user closed it already, or when it exited.
        let _ = connection
            .call_method(
                Some(self.server.as_str()),
                SERVER_PATH,
                Some(SERVER),
                "CloseNotification",
                &self.id,
            )
            .await;
    }
}

/// Sends what happens to the notification `id` to `events`, until the server closes it.
async fn follow(mut signals: MessageStream, id: u32, events: Sender<Event>) {
    let mut token = None;
    while let Some(signal) =
        std::future::poll_fn(|context| Pin::new(&mut signals).poll_next(context)).await
    {
        let Ok(signal) = signal else { continue };
        let header = signal.header();
        let body = signal.body();
        match header.member().map(|member| member.as_str()) {
            // It comes before the click it is for.
            Some("ActivationToken") => {
                if let Ok((of, value)) = body.deserialize::<(u32, String)>()
                    && of == id
                {
                    token = Some(value);
                }
            }
            Some("ActionInvoked") => {
                if let Ok((of, action)) = body.deserialize::<(u32, String)>()
                    && of == id
                    && action == DEFAULT
                {
                    let _ = events.send(Event::Open(token.take()));
                }
            }
            Some("NotificationClosed") => {
                if let Ok((of, _reason)) = body.deserialize::<(u32, u32)>()
                    && of == id
                {
                    let _ = events.send(Event::PopupClosed(id));
                    return;
                }
            }
            _ => {}
        }
    }
}
