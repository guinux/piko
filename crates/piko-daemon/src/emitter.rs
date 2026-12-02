//! The signals of one transaction, sent to its caller alone.

use piko_dbus::{encode_message, phase};
use piko_i18n::Message;
use zbus::ObjectPath;
use zbus::names::BusName;
use zbus::object_server::SignalEmitter;

use crate::transaction::TransactionObject;

/// Sends the signals of one transaction, from the worker's thread.
///
/// Each signal has a destination: the caller that created the transaction. Another user on the
/// bus does not see which packages it installs. A signal that cannot be sent is dropped: the
/// caller has left, and the service sees that through `NameOwnerChanged`.
#[derive(Debug)]
pub(crate) struct Emitter {
    emitter: SignalEmitter<'static>,
}

impl Emitter {
    /// The signals of the object at `path`, sent to `owner`, or to anyone on a connection with no
    /// bus.
    pub(crate) fn new(
        connection: &zbus::Connection,
        path: &str,
        owner: Option<&str>,
    ) -> zbus::Result<Self> {
        let path = ObjectPath::try_from(path.to_owned())?;
        let mut emitter = SignalEmitter::new(connection, path)?;
        if let Some(owner) = owner {
            emitter = emitter.set_destination(BusName::try_from(owner.to_owned())?);
        }
        Ok(Self { emitter })
    }

    /// Sends one signal, and waits until it is written.
    fn send(&self, signal: impl Future<Output = zbus::Result<()>>) {
        // A caller that has left cannot be told anything more.
        let _ = zbus::block_on(signal);
    }

    pub(crate) fn question(
        &self,
        id: u32,
        kind: &str,
        subject: &str,
        choices: &[String],
        defaults: &[u32],
    ) {
        self.send(TransactionObject::question(&self.emitter, id, kind, subject, choices, defaults));
    }

    pub(crate) fn notice(&self, level: &str, message: &Message) {
        self.send(TransactionObject::notice(&self.emitter, level, &encode_message(message)));
    }

    pub(crate) fn planned(&self, steps: &[(String, String, String)], held: &[String], size: u64) {
        self.send(TransactionObject::planned(&self.emitter, steps, held, size));
    }

    pub(crate) fn progress(&self, phase: &str, subject: &str, done: u64, total: u64) {
        self.send(TransactionObject::progress(&self.emitter, phase, subject, done, total));
    }

    /// A download's progress: `done` bytes of `total`, 0 when unknown.
    pub(crate) fn download(&self, file: &str, done: u64, total: u64) {
        self.progress(phase::DOWNLOAD, file, done, total);
    }

    pub(crate) fn scriptlet_output(
        &self,
        package: &str,
        kind: &str,
        succeeded: bool,
        lines: &[String],
    ) {
        self.send(TransactionObject::scriptlet_output(
            &self.emitter,
            package,
            kind,
            succeeded,
            lines,
        ));
    }

    pub(crate) fn database_refreshed(&self, file: &str, result: &str) {
        self.send(TransactionObject::database_refreshed(&self.emitter, file, result));
    }

    pub(crate) fn finished(&self, outcome: &str) {
        self.send(TransactionObject::finished(&self.emitter, outcome));
    }
}
