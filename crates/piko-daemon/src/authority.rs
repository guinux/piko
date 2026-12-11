//! Who may change the system: polkit's answer, one action at a time.

use std::collections::HashMap;
#[cfg(test)]
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(test)]
use std::task::{Poll, Waker};

use piko_dbus::Error;
use zbus::message::Header;
use zbus_polkit::policykit1::{AuthorityProxy, CheckAuthorizationFlags, Subject};

/// The detail polkit sets, to a string that is not empty, in an answer that refuses because the
/// user dismissed the authentication dialog.
const DISMISSED: &str = "polkit.dismissed";

/// What decides whether a caller may run an action.
#[derive(Debug)]
pub(crate) enum Authority {
    /// polkit's `org.freedesktop.PolicyKit1.Authority`, on the system bus.
    Polkit(AuthorityProxy<'static>),
    /// The same answer for every caller and every action, for the tests.
    #[cfg(test)]
    Fixed(bool),
    /// Yes for these actions, no for every other, for the tests.
    #[cfg(test)]
    Only(Vec<&'static str>),
    /// Yes for the plan action. Every other action waits until the test opens the gate, as a
    /// user who takes a while to authenticate does.
    #[cfg(test)]
    Gate(Arc<Gate>),
}

/// An answer a test gives when it chooses, for [`Authority::Gate`].
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct Gate {
    /// Whether an action is asked for, the answer once the test gives it, and the task that
    /// waits for it.
    state: Mutex<(bool, Option<bool>, Option<Waker>)>,
}

#[cfg(test)]
impl Gate {
    /// Whether an action other than the plan action is asked for.
    pub(crate) fn asked(&self) -> bool {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).0
    }

    /// Answers each waiting check, and each later one, with `allowed`.
    pub(crate) fn open(&self, allowed: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.1 = Some(allowed);
        if let Some(waker) = state.2.take() {
            waker.wake();
        }
    }

    /// The answer, once the test gives it.
    async fn answer(&self) -> bool {
        std::future::poll_fn(|context| {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.0 = true;
            match state.1 {
                Some(allowed) => Poll::Ready(allowed),
                None => {
                    state.2 = Some(context.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await
    }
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
    /// [`Error::Dismissed`] when polkit refuses because the user dismissed its authentication
    /// dialog.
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
                    let dismissed = answer
                        .details
                        .iter()
                        .any(|(key, value)| key.as_str() == DISMISSED && !value.is_empty());
                    if dismissed {
                        Err(Error::Dismissed(action.to_owned()))
                    } else {
                        Err(Error::NotAuthorized(action.to_owned()))
                    }
                }
            }
            #[cfg(test)]
            Self::Fixed(true) => Ok(()),
            #[cfg(test)]
            Self::Fixed(false) => Err(Error::NotAuthorized(action.to_owned())),
            #[cfg(test)]
            Self::Only(actions) if actions.contains(&action) => Ok(()),
            #[cfg(test)]
            Self::Only(_) => Err(Error::NotAuthorized(action.to_owned())),
            #[cfg(test)]
            Self::Gate(_) if action == piko_dbus::action::PLAN => Ok(()),
            #[cfg(test)]
            Self::Gate(gate) => {
                if gate.answer().await {
                    Ok(())
                } else {
                    Err(Error::NotAuthorized(action.to_owned()))
                }
            }
        }
    }
}
