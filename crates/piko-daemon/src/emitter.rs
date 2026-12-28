//! The signals of one transaction, sent to its caller alone.

use piko_db::solve::{Cause, RemovalCause, StepDetail, StepKind};
use piko_dbus::{
    ConflictEntry, MAX_CONFLICTS, StepEntry, blocker, cause, change, encode_message, phase,
    without_nul,
};
use piko_i18n::Message;
use piko_txn::conflict::{Blocker, FileConflict};
use zbus::ObjectPath;
use zbus::names::BusName;
use zbus::object_server::SignalEmitter;

use crate::transaction::TransactionObject;

/// Sends the signals of one transaction, from the worker's thread.
///
/// Each signal has a destination: the caller that created the transaction. Another user on the
/// bus does not see which packages it installs. A signal that cannot be sent is dropped: the
/// caller has left, and the service sees that through `NameOwnerChanged`.
///
/// Every text that is not piko's own goes through [`without_nul`]. The bus closes the connection of
/// a service that sends a NUL, and a closed bus stops the transaction that runs.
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
        let (subject, choices) = (without_nul(subject), clean(choices));
        self.send(TransactionObject::question(
            &self.emitter,
            id,
            kind,
            &subject,
            &choices,
            defaults,
        ));
    }

    pub(crate) fn notice(&self, level: &str, message: &Message) {
        self.send(TransactionObject::notice(&self.emitter, level, &encode_message(message)));
    }

    pub(crate) fn planned(&self, steps: &[(String, String, String)], held: &[String], size: u64) {
        self.send(TransactionObject::planned(&self.emitter, steps, held, size));
    }

    pub(crate) fn progress(&self, phase: &str, subject: &str, done: u64, total: u64) {
        let subject = without_nul(subject);
        self.send(TransactionObject::progress(&self.emitter, phase, &subject, done, total));
    }

    pub(crate) fn plan_details(&self, details: &[StepDetail], disk_change: i64) {
        let steps: Vec<StepEntry> = details.iter().map(step_entry).collect();
        self.send(TransactionObject::plan_details(&self.emitter, &steps, disk_change));
    }

    /// The paths that refused the transaction, at most [`MAX_CONFLICTS`] of them.
    pub(crate) fn file_conflicts(&self, conflicts: &[FileConflict]) {
        let entries: Vec<ConflictEntry> =
            conflicts.iter().take(MAX_CONFLICTS).map(conflict_entry).collect();
        let total = u64::try_from(conflicts.len()).unwrap_or(u64::MAX);
        self.send(TransactionObject::file_conflicts(&self.emitter, &entries, total));
    }

    pub(crate) fn pending_left(&self, paths: &[String]) {
        self.send(TransactionObject::pending_left(&self.emitter, &clean(paths)));
    }

    /// The installed packages that call for a restart, as `piko_txn::Report::restart_advised`
    /// names them.
    pub(crate) fn restart_advised(&self, packages: &[String]) {
        self.send(TransactionObject::restart_advised(&self.emitter, packages));
    }

    /// The services that still run a replaced file, as `piko_txn::Report::stale` names them.
    pub(crate) fn services_stale(&self, services: &[String]) {
        self.send(TransactionObject::services_stale(&self.emitter, services));
    }

    /// The options that can make the same request succeed, each a key of `piko_dbus::option`.
    pub(crate) fn retry_with(&self, options: &[&str]) {
        self.send(TransactionObject::retry_with(&self.emitter, options));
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
            &clean(lines),
        ));
    }

    pub(crate) fn scriptlet_line(&self, package: &str, kind: &str, line: &str) {
        let line = without_nul(line);
        self.send(TransactionObject::scriptlet_line(&self.emitter, package, kind, &line));
    }

    pub(crate) fn hook_line(&self, hook: &str, line: &str) {
        let (hook, line) = (without_nul(hook), without_nul(line));
        self.send(TransactionObject::hook_line(&self.emitter, &hook, &line));
    }

    pub(crate) fn database_refreshed(&self, file: &str, result: &str) {
        self.send(TransactionObject::database_refreshed(&self.emitter, file, result));
    }

    pub(crate) fn finished(&self, outcome: &str) {
        self.send(TransactionObject::finished(&self.emitter, outcome));
    }
}

/// Each of `texts`, as the wire can carry it.
pub(crate) fn clean(texts: &[String]) -> Vec<String> {
    texts.iter().map(|text| without_nul(text).into_owned()).collect()
}

/// One step of `PlanDetails`, as the wire carries it.
fn step_entry(detail: &StepDetail) -> StepEntry {
    let kind = match detail.kind {
        StepKind::Install => change::INSTALL,
        StepKind::Upgrade => change::UPGRADE,
        StepKind::Downgrade => change::DOWNGRADE,
        StepKind::Reinstall => change::REINSTALL,
        StepKind::Remove => change::REMOVE,
    };
    let cause = match detail.cause {
        Some(Cause::Requested | Cause::Removed { cause: RemovalCause::Requested }) => {
            cause::REQUESTED
        }
        Some(Cause::Sysupgrade) => cause::SYSUPGRADE,
        Some(Cause::Replaces { .. }) => cause::REPLACES,
        Some(Cause::Required { .. }) => cause::REQUIRED,
        Some(Cause::Removed { cause: RemovalCause::Replaced { .. } }) => cause::REPLACED,
        Some(Cause::Removed { cause: RemovalCause::Conflicts { .. } }) => cause::CONFLICTS,
        Some(Cause::Removed { cause: RemovalCause::Cascaded { .. } }) => cause::CASCADED,
        Some(Cause::Removed { cause: RemovalCause::Unneeded }) => cause::UNNEEDED,
        Some(Cause::Removed { cause: RemovalCause::Blocking }) => cause::BLOCKING,
        // A cause this version does not know, or a plan that was not explained.
        _ => "",
    };
    StepEntry {
        change: kind.to_owned(),
        name: detail.name.clone(),
        version: detail.version.clone(),
        from: detail.from.clone().unwrap_or_default(),
        download: detail.download,
        installed_size: detail.installed_size,
        replaced_size: detail.replaced_size,
        cause: cause.to_owned(),
        cause_package: detail.cause_package.clone().unwrap_or_default(),
    }
}

/// One path of `FileConflicts`, as the wire carries it.
fn conflict_entry(conflict: &FileConflict) -> ConflictEntry {
    let (kind, other) = match &conflict.blocker {
        Blocker::Target { other } => (blocker::TARGET, other.clone()),
        Blocker::Filesystem { owner } => (blocker::FILESYSTEM, owner.clone().unwrap_or_default()),
        Blocker::Unreachable { component, .. } => {
            (blocker::UNREACHABLE, component.to_string_lossy().into_owned())
        }
        // A blocker this version does not know.
        _ => ("", String::new()),
    };
    ConflictEntry {
        package: conflict.package.clone(),
        path: without_nul(&conflict.path.to_string_lossy()).into_owned(),
        blocker: kind.to_owned(),
        other: without_nul(&other).into_owned(),
    }
}
