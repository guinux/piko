//! Who may change the system: polkit's answer, one action at a time.

use std::collections::HashMap;
#[cfg(test)]
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
#[cfg(test)]
use std::task::{Poll, Waker};

use piko_dbus::Error;
use piko_net::Cancel;
use zbus::message::Header;
use zbus_polkit::policykit1::{AuthorityProxy, CheckAuthorizationFlags, Subject};

/// The detail polkit sets, to a string that is not empty, in an answer that refuses because the
/// user dismissed the authentication dialog.
const DISMISSED: &str = "polkit.dismissed";

/// What decides whether a caller may run an action, and the checks that wait for its answer.
///
/// polkit can ask the user to authenticate, and a check then waits as long as the user takes.
/// Each check has a cancellation ID of its own, so the service can withdraw the dialog when the
/// answer no longer matters: the transaction it was for has ended, or its caller has left the
/// bus. A withdrawn check answers with an error, which refuses.
#[derive(Debug)]
pub(crate) struct Authority {
    decider: Decider,
    waiting: Mutex<Vec<Waiting>>,
    /// The number of the next check, from which its cancellation ID is made.
    next: AtomicU64,
}

/// Who answers a check.
#[derive(Debug)]
enum Decider {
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

#[derive(Debug)]
struct Waiting {
    /// Its cancellation ID, unique in this process.
    id: String,
    /// The unique bus name of the caller it is about.
    caller: Option<String>,
    /// The transaction whose `Commit` asks, if one does.
    transaction: Option<u64>,
}

/// A check in [`Authority::waiting`], removed when this is dropped: when the check is answered,
/// and when the call that waits for it is dropped.
struct Registered<'a> {
    authority: &'a Authority,
    id: String,
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        self.authority.waiting().retain(|waiting| waiting.id != self.id);
    }
}

/// An answer a test gives when it chooses, for [`Authority::gate`].
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct Gate {
    state: Mutex<GateState>,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct GateState {
    /// Whether an action other than the plan action is asked for.
    asked: bool,
    /// The answer, once the test gives it.
    answer: Option<bool>,
    /// Whether the service withdrew a check that waits.
    cancelled: bool,
    /// The task that waits for the answer.
    waker: Option<Waker>,
}

#[cfg(test)]
impl Gate {
    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether an action other than the plan action is asked for.
    pub(crate) fn asked(&self) -> bool {
        self.state().asked
    }

    /// Whether the service withdrew a check that waits, as it asks polkit to.
    pub(crate) fn cancelled(&self) -> bool {
        self.state().cancelled
    }

    /// Answers each waiting check, and each later one, with `allowed`.
    pub(crate) fn open(&self, allowed: bool) {
        let mut state = self.state();
        state.answer = Some(allowed);
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }

    /// Records that the service withdrew a check. The answer is still the test's to give, so a
    /// test can also answer after a withdrawal, as polkit can when the two cross.
    fn cancel(&self) {
        self.state().cancelled = true;
    }

    async fn answer(&self) -> bool {
        std::future::poll_fn(|context| {
            let mut state = self.state();
            state.asked = true;
            match state.answer {
                Some(allowed) => Poll::Ready(allowed),
                None => {
                    state.waker = Some(context.waker().clone());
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
        Ok(Self::new(Decider::Polkit(AuthorityProxy::new(connection).await?)))
    }

    /// The same answer for every caller and every action.
    #[cfg(test)]
    pub(crate) fn fixed(allowed: bool) -> Self {
        Self::new(Decider::Fixed(allowed))
    }

    /// Yes for `actions`, no for every other.
    #[cfg(test)]
    pub(crate) fn only(actions: Vec<&'static str>) -> Self {
        Self::new(Decider::Only(actions))
    }

    /// Yes for the plan action, and the answer of `gate` for every other.
    #[cfg(test)]
    pub(crate) fn gate(gate: Arc<Gate>) -> Self {
        Self::new(Decider::Gate(gate))
    }

    fn new(decider: Decider) -> Self {
        Self { decider, waiting: Mutex::new(Vec::new()), next: AtomicU64::new(1) }
    }

    /// The checks that wait. A thread that panicked while it held the lock left the list
    /// whole: each change is one call on it.
    fn waiting(&self) -> MutexGuard<'_, Vec<Waiting>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the sender of the message `header` describes may run `action`. `transaction` is
    /// the number and the cancel flag of the transaction whose `Commit` asks, if one does.
    ///
    /// The subject is the sender's unique bus name, which the bus itself vouches for. polkit
    /// may ask the user to authenticate, through the agent of their session, so this call can
    /// take as long as the user takes, or until the service withdraws it
    /// ([`Authority::cancel_transaction`], [`Authority::cancel_caller`]).
    ///
    /// # Errors
    ///
    /// [`Error::NotAuthorized`] when polkit refuses, when the message names no sender, when
    /// polkit cannot be asked at all, when the service withdrew the check, and when the
    /// transaction is cancelled already. Each refuses: the check fails closed.
    /// [`Error::Dismissed`] when polkit refuses because the user dismissed its authentication
    /// dialog.
    pub(crate) async fn check(
        &self,
        header: &Header<'_>,
        action: &str,
        transaction: Option<(u64, &Cancel)>,
    ) -> Result<(), Error> {
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        let id = format!("piko-daemon-{number}");
        let caller = header.sender().map(|name| name.as_str().to_owned());
        let of = transaction.map(|(number, _)| number);
        self.waiting().push(Waiting { id: id.clone(), caller, transaction: of });
        let _registered = Registered { authority: self, id: id.clone() };
        // Read once the check is in the list. The cancel raises the flag, then withdraws what the
        // list holds: so either it withdraws this check, or this sees the flag. Otherwise the second
        // action of a `Commit` could ask for a password for a transaction that is over.
        if transaction.is_some_and(|(_, cancel)| cancel.is_requested()) {
            return Err(Error::NotAuthorized(format!("{action}: the transaction is cancelled")));
        }
        self.ask(header, action, &id).await
    }

    /// The answer to one check, whose cancellation ID is `id`.
    async fn ask(&self, header: &Header<'_>, action: &str, id: &str) -> Result<(), Error> {
        match &self.decider {
            Decider::Polkit(proxy) => {
                let subject = Subject::new_for_message_header(header).map_err(|_| {
                    Error::NotAuthorized(format!("{action}: the call names no sender"))
                })?;
                let answer = proxy
                    .check_authorization(
                        &subject,
                        action,
                        &HashMap::new(),
                        CheckAuthorizationFlags::ALLOW_USER_INTERACTION,
                        id,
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
            Decider::Fixed(true) => Ok(()),
            #[cfg(test)]
            Decider::Fixed(false) => Err(Error::NotAuthorized(action.to_owned())),
            #[cfg(test)]
            Decider::Only(actions) if actions.contains(&action) => Ok(()),
            #[cfg(test)]
            Decider::Only(_) => Err(Error::NotAuthorized(action.to_owned())),
            #[cfg(test)]
            Decider::Gate(_) if action == piko_dbus::action::PLAN => Ok(()),
            #[cfg(test)]
            Decider::Gate(gate) => {
                if gate.answer().await {
                    Ok(())
                } else {
                    Err(Error::NotAuthorized(action.to_owned()))
                }
            }
        }
    }

    /// Withdraws the checks the `Commit` of transaction `number` waits for. The transaction has
    /// ended, so its authentication dialog asks for nothing any more.
    pub(crate) async fn cancel_transaction(&self, number: u64) {
        self.cancel(|waiting| waiting.transaction == Some(number)).await;
    }

    /// Withdraws the checks about the caller `name`, which has left the bus: nobody waits for
    /// their answer.
    pub(crate) async fn cancel_caller(&self, name: &str) {
        self.cancel(|waiting| waiting.caller.as_deref() == Some(name)).await;
    }

    /// Withdraws each check that waits and `matches` selects.
    async fn cancel(&self, matches: impl Fn(&Waiting) -> bool) {
        for id in self.ids(matches) {
            match &self.decider {
                // A check answered meanwhile has no ID any more, and polkit refuses its
                // cancellation: there is nothing left to withdraw.
                Decider::Polkit(proxy) => {
                    let _ = proxy.cancel_check_authorization(&id).await;
                }
                #[cfg(test)]
                Decider::Gate(gate) => gate.cancel(),
                #[cfg(test)]
                Decider::Fixed(_) | Decider::Only(_) => {}
            }
        }
    }

    /// The cancellation IDs of the checks that wait and `matches` selects.
    fn ids(&self, matches: impl Fn(&Waiting) -> bool) -> Vec<String> {
        let waiting = self.waiting();
        waiting.iter().filter(|each| matches(each)).map(|each| each.id.clone()).collect()
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// A `Commit` that asks for a second action after its transaction was cancelled opens no dialog:
    /// the withdrawal is over, and nothing would close it.
    #[test]
    fn a_check_for_a_cancelled_transaction_asks_nothing() {
        let gate = Arc::new(Gate::default());
        let authority = Authority::gate(Arc::clone(&gate));
        let message = zbus::Message::method_call("/", "Commit").build(&()).unwrap();
        let cancel = Cancel::new();
        cancel.request();
        let action = piko_dbus::action::OVERWRITE;
        let refused =
            zbus::block_on(authority.check(&message.header(), action, Some((1, &cancel))));
        assert!(matches!(refused, Err(Error::NotAuthorized(_))), "{refused:?}");
        assert!(!gate.asked());
    }

    /// A withdrawal selects the checks of its transaction, or of its caller, and no other. A
    /// check leaves the list once it is answered.
    #[test]
    fn a_withdrawal_selects_its_own_checks() {
        let authority = &Authority::fixed(true);
        let register = move |caller: &str, transaction: Option<u64>| {
            let id = format!("{caller}-{transaction:?}");
            authority.waiting().push(Waiting {
                id: id.clone(),
                caller: Some(caller.to_owned()),
                transaction,
            });
            Registered { authority, id }
        };
        let first = register(":1.1", Some(1));
        let _second = register(":1.1", None);
        let _third = register(":1.2", Some(2));

        let of_one = authority.ids(|waiting| waiting.transaction == Some(1));
        assert_eq!(of_one, [":1.1-Some(1)"]);
        let of_caller = authority.ids(|waiting| waiting.caller.as_deref() == Some(":1.1"));
        assert_eq!(of_caller, [":1.1-Some(1)", ":1.1-None"]);

        drop(first);
        assert!(authority.ids(|waiting| waiting.transaction == Some(1)).is_empty());
    }
}
