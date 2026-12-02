//! Who may change the system: polkit's answer, one action at a time.

use std::collections::HashMap;

use piko_dbus::Error;
use zbus::message::Header;
use zbus_polkit::policykit1::{AuthorityProxy, CheckAuthorizationFlags, Subject};

/// What decides whether a caller may run an action.
pub(crate) enum Authority {
    /// polkit's `org.freedesktop.PolicyKit1.Authority`, on the system bus.
    Polkit(AuthorityProxy<'static>),
    /// The same answer for every caller and every action, for the tests.
    #[cfg(test)]
    Fixed(bool),
}

impl Authority {
    /// polkit's authority, reached over `connection`.
    pub(crate) async fn polkit(connection: &zbus::Connection) -> zbus::Result<Self> {
        Ok(Self::Polkit(AuthorityProxy::new(connection).await?))
    }

    /// Whether the sender of the message `header` describes may run `action`.
    ///
    /// The subject is the sender's unique bus name, which the bus itself vouches for. polkit
    /// may ask the user to authenticate, through the agent of their session, so this call can
    /// take as long as the user takes.
    ///
    /// # Errors
    ///
    /// [`Error::NotAuthorized`] when polkit refuses, when the message names no sender, and when
    /// polkit cannot be asked at all. Each refuses: the check fails closed.
    pub(crate) async fn check(&self, header: &Header<'_>, action: &str) -> Result<(), Error> {
        match self {
            Self::Polkit(proxy) => {
                let subject = Subject::new_for_message_header(header).map_err(|_| {
                    Error::NotAuthorized(format!("{action}: the call names no sender"))
                })?;
                let answer = proxy
                    .check_authorization(
                        &subject,
                        action,
                        &HashMap::new(),
                        CheckAuthorizationFlags::ALLOW_USER_INTERACTION,
                        "",
                    )
                    .await
                    .map_err(|error| {
                        Error::NotAuthorized(format!(
                            "{action}: polkit could not be asked: {error}"
                        ))
                    })?;
                if answer.is_authorized {
                    Ok(())
                } else {
                    Err(Error::NotAuthorized(action.to_owned()))
                }
            }
            #[cfg(test)]
            Self::Fixed(true) => Ok(()),
            #[cfg(test)]
            Self::Fixed(false) => Err(Error::NotAuthorized(action.to_owned())),
        }
    }
}
