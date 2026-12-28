//! The object at `/org/manjaro/Piko1`: one method per kind of transaction.

use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, mpsc};

use piko_dbus::{
    Error, KeyList, MAX_FILE_SIZE, MAX_FILES, MAX_PATH_LEN, MAX_READS, MAX_TARGET_LEN, MAX_TARGETS,
    PendingContents, PendingEntry, WireMessage, action, option, resolution,
};
use piko_net::Cancel;
use piko_txn::ReasonPolicy;
use piko_txn::merge::Pair;
use piko_txn::session::RemovalRequest;
use zbus::{OwnedObjectPath, OwnedVariant, interface, message::Header};

use crate::authority::Authority;
use crate::background;
use crate::emitter::Emitter;
use crate::keys;
use crate::pending;
use crate::restart;
use crate::service::Service;
use crate::transaction::{SharedPhase, TransactionObject};
use crate::worker::{InstallOptions, PackageFile, RefreshOptions, Request, UpgradeOptions, Worker};

/// The service's `org.manjaro.Piko1.Manager` object.
pub(crate) struct Manager {
    /// Shared with each transaction object, whose `Commit` asks it for the change.
    authority: Arc<Authority>,
    service: Arc<Service>,
}

impl Manager {
    /// A manager that asks `authority` before each change.
    pub(crate) const fn new(authority: Arc<Authority>, service: Arc<Service>) -> Self {
        Self { authority, service }
    }

    /// Checks the arguments, that no transaction runs, then the caller's authorization for
    /// `action`, and returns the options. The `overwrite` action, which a call with patterns
    /// needs, is asked for at `Commit`, with the change ([`commit_actions`]).
    ///
    /// In that order: a request the service refuses anyway must not make a user type a
    /// password first. One action and not a list: `auth_admin_keep` keeps the answer for the same
    /// action alone, so each other action opens a dialog of its own.
    async fn admit(
        &self,
        header: &Header<'_>,
        action: &str,
        targets: Option<&[String]>,
        options: &HashMap<String, OwnedVariant>,
        known: &[&'static str],
    ) -> Result<Flags, Error> {
        if let Some(targets) = targets {
            check_targets(targets)?;
        }
        let flags = read_options(options, known)?;
        if flags.has(option::AS_DEPS) && flags.has(option::AS_EXPLICIT) {
            return Err(Error::InvalidArguments(format!(
                "{} and {} exclude each other",
                option::AS_DEPS,
                option::AS_EXPLICIT
            )));
        }
        self.service.check_free()?;
        self.authority.check(header, action, None).await?;
        Ok(flags)
    }

    /// Asks polkit for the merge action, then runs `resolve` on the configuration file the service
    /// reads, while no transaction runs. The arguments are checked before.
    async fn resolve(
        &self,
        header: &Header<'_>,
        resolve: impl FnOnce(&Path) -> Result<WireMessage, Error> + Send + 'static,
    ) -> Result<WireMessage, Error> {
        self.service.check_free()?;
        self.authority.check(header, action::MERGE, None).await?;
        // Asked again after polkit, which can take as long as the user takes: a transaction
        // that started meanwhile writes the files the resolution would write.
        let held = self.service.hold("a pending file is being resolved")?;
        let pacman_conf = self.service.config.pacman_conf.clone();
        background::off_the_bus("piko-pending", move || {
            let resolved = resolve(&pacman_conf);
            drop(held);
            resolved
        })
        .await?
    }

    /// Serves a transaction object for `request`, owned by the caller of `header`, and starts
    /// its worker. The worker waits for `Start`. `Commit` asks polkit for `commit_actions`.
    async fn create(
        &self,
        header: &Header<'_>,
        connection: &zbus::Connection,
        request: Request,
        commit_actions: Vec<&'static str>,
    ) -> Result<OwnedObjectPath, Error> {
        let owner = header.sender().map(|name| name.as_str().to_owned());
        let cancel = Cancel::new();
        let (control, receiver) = mpsc::channel();
        let reservation = self.service.reserve(owner.clone(), cancel.clone(), control.clone())?;
        // Dropping the reservation, on each error below, frees the service.
        let path = reservation.path.clone();
        let object_path = OwnedObjectPath::try_from(path.clone()).map_err(Error::ZBus)?;
        let phase = SharedPhase::new();
        let object = TransactionObject {
            owner: owner.clone(),
            number: reservation.number,
            phase: phase.clone(),
            control,
            cancel: cancel.clone(),
            authority: Arc::clone(&self.authority),
            commit_actions,
        };
        let emitter = Emitter::new(connection, &path, owner.as_deref()).map_err(Error::ZBus)?;
        connection.object_server().at(path.as_str(), object).await.map_err(Error::ZBus)?;
        let worker = Worker {
            service: Arc::clone(&self.service),
            authority: Arc::clone(&self.authority),
            connection: connection.clone(),
            reservation,
            phase,
            control: receiver,
            cancel,
            emitter: Arc::new(emitter),
        };
        let started = std::thread::Builder::new()
            .name("piko-transaction".to_owned())
            .spawn(move || worker.run(&request));
        if let Err(error) = started {
            // The worker was dropped with its thread, and its reservation with it: the service
            // is free. The object it would have removed is removed here.
            let _ = connection.object_server().remove::<TransactionObject, _>(path.as_str()).await;
            return Err(Error::Failed(format!("the transaction could not be started: {error}")));
        }
        Ok(object_path)
    }
}

#[interface(name = "org.manjaro.Piko1.Manager")]
impl Manager {
    /// Installs `targets` from the repositories, with their dependencies.
    async fn install(
        &self,
        targets: Vec<String>,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let _call = self.service.enter()?;
        let (first, change) = split_actions(action::INSTALL, &options);
        let flags = self.admit(&header, first, Some(&targets), &options, &option::INSTALL).await?;
        let commit = commit_actions(change, &flags);
        let request = Request::Install { targets, files: Vec::new(), options: install(flags) };
        self.create(&header, connection, request, commit).await
    }

    /// Installs the package files `files` holds, with their dependencies from the
    /// repositories.
    async fn install_files(
        &self,
        files: Vec<zbus::OwnedFd>,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let _call = self.service.enter()?;
        let files = check_files(files)?;
        // The service copies each file before the plan, as root, so the change is asked for
        // first: a caller must not fill the disk of the service without authenticating. It covers
        // the refresh, as in `split_actions`.
        let flags = self.admit(&header, action::INSTALL, None, &options, &option::INSTALL).await?;
        let commit = commit_actions(None, &flags);
        let request = Request::Install { targets: Vec::new(), files, options: install(flags) };
        self.create(&header, connection, request, commit).await
    }

    /// Removes the installed packages `targets` names.
    async fn remove(
        &self,
        targets: Vec<String>,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let _call = self.service.enter()?;
        let flags =
            self.admit(&header, action::PLAN, Some(&targets), &options, &option::REMOVE).await?;
        let commit = commit_actions(Some(action::REMOVE), &flags);
        let options = RemovalRequest {
            recursive: flags.has(option::RECURSIVE),
            cascade: flags.has(option::CASCADE),
            nodeps: flags.has(option::NODEPS),
            no_save: flags.has(option::NO_SAVE),
            explain: true,
        };
        self.create(&header, connection, Request::Remove { targets, options }, commit).await
    }

    /// Upgrades every installed package the repositories have moved on from.
    async fn upgrade(
        &self,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let _call = self.service.enter()?;
        let (first, change) = split_actions(action::UPGRADE, &options);
        let flags = self.admit(&header, first, None, &options, &option::UPGRADE).await?;
        let commit = commit_actions(change, &flags);
        let options = UpgradeOptions {
            refresh: flags.has(option::REFRESH),
            downgrade: flags.has(option::DOWNGRADE),
            allow_broken_links: flags.has(option::ALLOW_BROKEN_LINKS),
            overwrite: flags.overwrite,
        };
        self.create(&header, connection, Request::Upgrade { options }, commit).await
    }

    /// Undoes the newest transaction that is not undone.
    async fn undo(
        &self,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let _call = self.service.enter()?;
        let flags = self.admit(&header, action::PLAN, None, &options, &option::UNDO).await?;
        let commit = commit_actions(Some(action::UNDO), &flags);
        let request = Request::Undo { overwrite: flags.overwrite };
        self.create(&header, connection, request, commit).await
    }

    /// The `.pacnew` and `.pacsave` files the installed packages left, and the problems met
    /// while looking for them.
    async fn list_pending(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(Vec<PendingEntry>, Vec<WireMessage>), Error> {
        let _call = self.service.enter()?;
        self.authority.check(&header, action::LIST_PENDING, None).await?;
        // After polkit, so a caller polkit refuses never makes another one busy.
        let listing = background::Slot::take(
            &self.service.listing_pending,
            1,
            "the pending files are being listed for another caller",
        )?;
        let pacman_conf = self.service.config.pacman_conf.clone();
        background::off_the_bus("piko-pending", move || {
            let list = pending::list(&pacman_conf);
            drop(listing);
            list
        })
        .await
    }

    /// The keys of the signature keyring, each with where its trust comes from.
    async fn list_keys(&self, #[zbus(header)] header: Header<'_>) -> Result<KeyList, Error> {
        let _call = self.service.enter()?;
        self.authority.check(&header, action::LIST_KEYS, None).await?;
        // After polkit, so a caller polkit refuses never makes another one busy.
        let listing = background::Slot::take(
            &self.service.listing_keys,
            1,
            "the keys are being listed for another caller",
        )?;
        let pacman_conf = self.service.config.pacman_conf.clone();
        background::off_the_bus("piko-keys", move || {
            let list = keys::list_system(&pacman_conf);
            drop(listing);
            list
        })
        .await
    }

    /// The two files of a pending file `ListPending` gave, and the base of a three-way merge.
    async fn read_pending(
        &self,
        pacfile: String,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<PendingContents, Error> {
        let _call = self.service.enter()?;
        check_path(&pacfile)?;
        self.authority.check(&header, action::MERGE, None).await?;
        // After polkit, as a listing is. Each read scans the pending files again and holds up to
        // three files in memory, so only a few run at once.
        let reading = background::Slot::take(
            &self.service.reading_pending,
            MAX_READS,
            "too many pending files are being read; call again",
        )?;
        let pacman_conf = self.service.config.pacman_conf.clone();
        background::off_the_bus("piko-pending", move || {
            let read = pending::read(&pacfile, &pacman_conf);
            drop(reading);
            read
        })
        .await?
    }

    /// Writes a merge of the pair that `ReadPending` gave, and answers why it failed, or an empty
    /// message. A pair that changed since is refused.
    async fn merge_pending(
        &self,
        pacfile: String,
        target: Vec<u8>,
        pending: Vec<u8>,
        merged: Vec<u8>,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<WireMessage, Error> {
        let _call = self.service.enter()?;
        check_path(&pacfile)?;
        pending::check_merge(&target, &pending, &merged)?;
        let read = Pair { target: Some(target), pacfile: Some(pending) };
        self.resolve(&header, move |pacman_conf| {
            pending::resolve(&pacfile, resolution::MERGE, &merged, Some(&read), pacman_conf)
        })
        .await
    }

    /// Resolves a pending file `ListPending` gave, and answers why it failed, or an empty
    /// message.
    async fn resolve_pending(
        &self,
        pacfile: String,
        resolution: String,
        merged: Vec<u8>,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<WireMessage, Error> {
        let _call = self.service.enter()?;
        check_path(&pacfile)?;
        pending::check_resolution(&resolution, &merged)?;
        self.resolve(&header, move |pacman_conf| {
            pending::resolve(&pacfile, &resolution, &merged, None, pacman_conf)
        })
        .await
    }

    /// Restarts those of `services` that still run old versions, and answers why it failed, or an
    /// empty message, and what `systemctl` printed.
    async fn restart_services(
        &self,
        services: Vec<String>,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(WireMessage, Vec<String>), Error> {
        let _call = self.service.enter()?;
        check_targets(&services)?;
        self.service.check_free()?;
        self.authority.check(&header, action::RESTART_SERVICES, None).await?;
        // Asked again after polkit, as a resolution is.
        let held = self.service.hold("services are being restarted")?;
        let pacman_conf = self.service.config.pacman_conf.clone();
        background::off_the_bus("piko-services", move || {
            let restarted = restart::services(&services, &pacman_conf);
            drop(held);
            restarted
        })
        .await
    }

    /// Downloads the repository databases again.
    async fn refresh(
        &self,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let _call = self.service.enter()?;
        let flags =
            self.admit(&header, action::REFRESH, None, &options, &option::REFRESH_KEYS).await?;
        let options =
            RefreshOptions { force: flags.has(option::FORCE), files: flags.has(option::FILES) };
        // A refresh has no plan, and no `Commit`: the refresh action, asked for above, covers it.
        self.create(&header, connection, Request::Refresh { options }, Vec::new()).await
    }
}

/// The polkit action a request asks for before its plan, and the one it leaves to `Commit`.
/// `change` is the action of what the request does.
///
/// A request that refreshes first writes the databases as root before the plan, so it asks for
/// something at once. It asks for the change itself, which covers its refresh, and `Commit` then
/// asks for nothing more: the user types one password for one request. Who may refresh the
/// databases and not make the change is refused before the refresh.
fn split_actions(
    change: &'static str,
    options: &HashMap<String, OwnedVariant>,
) -> (&'static str, Option<&'static str>) {
    if asks(options, option::REFRESH) { (change, None) } else { (action::PLAN, Some(change)) }
}

/// The polkit actions `Commit` asks for: `change`, when planning did not ask for it, and the
/// overwrite action when `flags` names patterns.
fn commit_actions(change: Option<&'static str>, flags: &Flags) -> Vec<&'static str> {
    let mut actions: Vec<&'static str> = change.into_iter().collect();
    if !flags.overwrite.is_empty() {
        actions.push(action::OVERWRITE);
    }
    actions
}

/// Whether `options` sets `key` to true. A value of another type is refused later, by
/// [`read_options`].
fn asks(options: &HashMap<String, OwnedVariant>, key: &str) -> bool {
    options.get(key).is_some_and(|value| value.downcast_ref::<bool>().unwrap_or(false))
}

fn install(flags: Flags) -> InstallOptions {
    let reasons = if flags.has(option::AS_DEPS) {
        ReasonPolicy::AllDeps
    } else if flags.has(option::AS_EXPLICIT) {
        ReasonPolicy::AllExplicit
    } else {
        ReasonPolicy::AsResolved
    };
    InstallOptions {
        needed: flags.has(option::NEEDED),
        reasons,
        refresh: flags.has(option::REFRESH),
        allow_broken_links: flags.has(option::ALLOW_BROKEN_LINKS),
        overwrite: flags.overwrite,
    }
}

/// The package files of an `InstallFiles` call, each checked to be a regular file within
/// [`MAX_FILE_SIZE`], with the length it has now.
///
/// Checked before polkit is asked, as the other arguments. A descriptor that is not a regular
/// file could be a pipe a caller never closes, and the copy would never end. The copy reads the
/// length checked here, so a file the caller makes longer later cannot pass the bound.
fn check_files(files: Vec<zbus::OwnedFd>) -> Result<Vec<PackageFile>, Error> {
    if files.is_empty() {
        return Err(Error::InvalidArguments("no package file is passed".to_owned()));
    }
    if files.len() > MAX_FILES {
        return Err(Error::InvalidArguments(format!(
            "{} package files are passed, and the limit is {MAX_FILES}",
            files.len()
        )));
    }
    files
        .into_iter()
        .map(|fd| {
            let file = File::from(std::os::fd::OwnedFd::from(fd));
            let metadata = file.metadata().map_err(|error| {
                Error::InvalidArguments(format!("a package file cannot be read: {error}"))
            })?;
            if !metadata.is_file() {
                return Err(Error::InvalidArguments(
                    "a package file is not a regular file".to_owned(),
                ));
            }
            if metadata.len() > MAX_FILE_SIZE {
                return Err(Error::InvalidArguments(format!(
                    "a package file is larger than {MAX_FILE_SIZE} bytes"
                )));
            }
            Ok(PackageFile { file, length: metadata.len() })
        })
        .collect()
}

/// The options of one call: the boolean keys set to true, and the `overwrite` patterns.
#[derive(Debug)]
pub(crate) struct Flags {
    set: Vec<&'static str>,
    overwrite: Vec<String>,
}

impl Flags {
    fn has(&self, key: &str) -> bool {
        self.set.contains(&key)
    }
}

/// Reads `options`: each key must be one of `known`, and each value a boolean, apart from
/// `overwrite`, a bounded list of patterns.
///
/// An option the service ignored would let a caller believe it applied, so an unknown key is
/// refused, not skipped.
fn read_options(
    options: &HashMap<String, OwnedVariant>,
    known: &[&'static str],
) -> Result<Flags, Error> {
    let mut unknown: Vec<&str> =
        options.keys().map(String::as_str).filter(|key| !known.contains(key)).collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(Error::InvalidArguments(format!("unknown option: {}", unknown.join(", "))));
    }
    let mut set = Vec::new();
    let mut overwrite = Vec::new();
    for key in known {
        let Some(value) = options.get(*key) else { continue };
        if *key == option::OVERWRITE {
            overwrite = patterns(value)?;
            continue;
        }
        let value = value
            .downcast_ref::<bool>()
            .map_err(|_| Error::InvalidArguments(format!("option {key} takes a boolean")))?;
        if value {
            set.push(*key);
        }
    }
    Ok(Flags { set, overwrite })
}

/// The `overwrite` patterns `value` holds, each checked as a target is.
fn patterns(value: &OwnedVariant) -> Result<Vec<String>, Error> {
    let refused =
        || Error::InvalidArguments(format!("option {} takes a list of strings", option::OVERWRITE));
    let owned = value.try_clone().map_err(|_| refused())?;
    let patterns = Vec::<String>::try_from(owned).map_err(|_| refused())?;
    if !patterns.is_empty() {
        check_targets(&patterns)?;
    }
    Ok(patterns)
}

/// Checks the path of a pending file: one non-empty string within [`MAX_PATH_LEN`].
fn check_path(path: &str) -> Result<(), Error> {
    if path.is_empty() || path.len() > MAX_PATH_LEN {
        return Err(Error::InvalidArguments(format!(
            "a pending file path holds 1 to {MAX_PATH_LEN} bytes"
        )));
    }
    Ok(())
}

/// Refuses a target list that is empty, too long, or holds a target that is empty or too long.
fn check_targets(targets: &[String]) -> Result<(), Error> {
    if targets.is_empty() {
        return Err(Error::InvalidArguments("no target is named".to_owned()));
    }
    if targets.len() > MAX_TARGETS {
        return Err(Error::InvalidArguments(format!(
            "{} targets are named, and the limit is {MAX_TARGETS}",
            targets.len()
        )));
    }
    if targets.iter().any(String::is_empty) {
        return Err(Error::InvalidArguments("a target is empty".to_owned()));
    }
    if targets.iter().any(|target| target.len() > MAX_TARGET_LEN) {
        return Err(Error::InvalidArguments(format!(
            "a target is longer than {MAX_TARGET_LEN} bytes"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use piko_dbus::ManagerProxy;
    use zbus::Variant;

    use super::*;
    use crate::tests::{connect, connect_with, unused_service};

    fn install(
        authorized: bool,
        targets: &[&str],
        options: HashMap<&str, Variant<'_>>,
    ) -> Result<OwnedObjectPath, Error> {
        let (_server, client) = connect(authorized, unused_service());
        zbus::block_on(async {
            let proxy = ManagerProxy::new(&client).await.unwrap();
            proxy.install(targets, options).await.map_err(Error::from)
        })
    }

    #[test]
    fn an_authorized_call_gets_a_transaction_object() {
        let path = install(true, &["foo"], HashMap::new()).unwrap();
        assert!(path.as_str().starts_with(piko_dbus::TRANSACTION_PATH_PREFIX), "{path:?}");
    }

    #[test]
    fn a_caller_polkit_refuses_is_not_authorized() {
        let error = install(false, &["foo"], HashMap::new()).unwrap_err();
        assert_eq!(error, Error::NotAuthorized(action::PLAN.to_owned()));
    }

    /// The arguments are checked first, so a refused request never reaches polkit, and never
    /// asks a user for a password.
    #[test]
    fn invalid_arguments_are_refused_before_polkit_is_asked() {
        let error = install(false, &[], HashMap::new()).unwrap_err();
        assert!(matches!(error, Error::InvalidArguments(_)), "{error:?}");

        let options = HashMap::from([("root", Variant::from("/mnt"))]);
        let error = install(false, &["foo"], options).unwrap_err();
        assert_eq!(error, Error::InvalidArguments("unknown option: root".to_owned()));
    }

    /// A second request while a transaction runs is refused before polkit is asked.
    #[test]
    fn a_second_request_is_busy_before_polkit_is_asked() {
        let service = unused_service();
        let (control, _receiver) = mpsc::channel();
        let _reserved = service.reserve(None, Cancel::new(), control).unwrap();
        let (_server, client) = connect(false, service);
        let error = zbus::block_on(async {
            let proxy = ManagerProxy::new(&client).await.unwrap();
            Error::from(proxy.remove(&["foo"], HashMap::new()).await.unwrap_err())
        });
        assert!(matches!(error, Error::Busy(_)), "{error:?}");
    }

    /// A key another method takes, a value that is not a boolean, and two keys that exclude
    /// each other are all refused, before polkit is asked.
    #[test]
    fn each_method_takes_its_own_boolean_options() {
        let (_server, client) = connect(false, unused_service());
        let refused = |options: HashMap<&str, Variant<'_>>| {
            zbus::block_on(async {
                let proxy = ManagerProxy::new(&client).await.unwrap();
                Error::from(proxy.install(&["foo"], options).await.unwrap_err())
            })
        };

        let error = refused(HashMap::from([(option::DOWNGRADE, Variant::from(true))]));
        assert_eq!(error, Error::InvalidArguments("unknown option: downgrade".to_owned()));
        let error = refused(HashMap::from([(option::NEEDED, Variant::from("yes"))]));
        assert_eq!(error, Error::InvalidArguments("option needed takes a boolean".to_owned()));
        let error = refused(HashMap::from([
            (option::AS_DEPS, Variant::from(true)),
            (option::AS_EXPLICIT, Variant::from(true)),
        ]));
        assert!(matches!(error, Error::InvalidArguments(_)), "{error:?}");

        // Every boolean key of the method reaches polkit, which refuses here.
        let options = option::INSTALL
            .iter()
            .filter(|key| **key != option::OVERWRITE)
            .map(|key| (*key, Variant::from(false)))
            .collect();
        assert_eq!(refused(options), Error::NotAuthorized(action::PLAN.to_owned()));
    }

    /// `overwrite` takes a list of patterns, checked as targets are, and a list that is not
    /// empty asks for the overwrite action too, at `Commit`, with the change.
    #[test]
    fn overwrite_takes_patterns_and_asks_for_its_own_action() {
        let (_server, client) = connect_with(Authority::only(vec![action::PLAN]), unused_service());
        let install = |patterns: Variant<'static>| {
            zbus::block_on(async {
                let proxy = ManagerProxy::new(&client).await.unwrap();
                let options = HashMap::from([(option::OVERWRITE, patterns)]);
                proxy.install(&["foo"], options).await.map_err(Error::from)
            })
        };

        let error = install(Variant::from(true)).unwrap_err();
        assert_eq!(
            error,
            Error::InvalidArguments("option overwrite takes a list of strings".to_owned())
        );
        let error = install(Variant::from(vec![String::new()])).unwrap_err();
        assert!(matches!(error, Error::InvalidArguments(_)), "{error:?}");
        // The plan needs no more than the plan action.
        assert!(install(Variant::from(vec!["usr/lib/*".to_owned()])).is_ok());

        let flags = |patterns: Vec<String>| {
            let options = HashMap::from([(
                option::OVERWRITE.to_owned(),
                OwnedVariant::try_from(Variant::from(patterns)).unwrap(),
            )]);
            read_options(&options, &option::INSTALL).unwrap()
        };
        let patterns = flags(vec!["usr/lib/*".to_owned()]);
        assert_eq!(
            commit_actions(Some(action::INSTALL), &patterns),
            [action::INSTALL, action::OVERWRITE]
        );
        assert_eq!(commit_actions(Some(action::INSTALL), &flags(Vec::new())), [action::INSTALL]);
        // The install of package files asked for the change already.
        assert_eq!(commit_actions(None, &patterns), [action::OVERWRITE]);
    }

    /// A request that refreshes first asks for its change once, before the refresh, and never for
    /// the refresh action. Without a refresh, `Commit` asks for the change.
    #[test]
    fn a_request_that_refreshes_asks_for_its_change_once() {
        for change in [action::INSTALL, action::UPGRADE] {
            let request = |allowed: Vec<&'static str>, refresh: bool| {
                let (_server, client) = connect_with(Authority::only(allowed), unused_service());
                zbus::block_on(async {
                    let proxy = ManagerProxy::new(&client).await.unwrap();
                    let options = HashMap::from([(option::REFRESH, Variant::from(refresh))]);
                    let created = if change == action::INSTALL {
                        proxy.install(&["foo"], options).await
                    } else {
                        proxy.upgrade(options).await
                    };
                    created.map(drop).map_err(Error::from)
                })
            };
            assert_eq!(request(vec![change], true), Ok(()));
            assert_eq!(
                request(vec![action::PLAN, action::REFRESH], true),
                Err(Error::NotAuthorized(change.to_owned()))
            );
            assert_eq!(request(vec![action::PLAN], false), Ok(()));

            let at_commit = |refresh: bool| {
                let options =
                    HashMap::from([(option::REFRESH.to_owned(), OwnedVariant::from(refresh))]);
                let flags = read_options(&options, &option::UPGRADE).unwrap();
                commit_actions(split_actions(change, &options).1, &flags)
            };
            assert!(at_commit(true).is_empty());
            assert_eq!(at_commit(false), [change]);
        }
    }

    /// The install of package files covers its refresh too: one dialog, before the copy.
    #[test]
    fn an_install_of_files_that_refreshes_asks_for_the_install_alone() {
        let only = Authority::only(vec![action::INSTALL]);
        let (_server, client) = connect_with(only, unused_service());
        let file = std::fs::File::open(env!("CARGO_MANIFEST_DIR").to_owned() + "/Cargo.toml");
        let descriptor = zbus::Fd::from(std::os::fd::OwnedFd::from(file.unwrap()));
        let options = HashMap::from([(option::REFRESH, Variant::from(true))]);
        let created = zbus::block_on(async {
            let proxy = ManagerProxy::new(&client).await.unwrap();
            proxy.install_files(&[descriptor], options).await
        });
        assert!(created.is_ok(), "{created:?}");
    }

    /// The list asks for the list action, and the other pending-file methods for the merge
    /// action, after their arguments are checked.
    #[test]
    fn the_pending_file_methods_ask_for_their_actions() {
        let (_server, client) = connect(false, unused_service());
        zbus::block_on(async {
            let proxy = ManagerProxy::new(&client).await.unwrap();
            let refused = Error::NotAuthorized(action::MERGE.to_owned());
            assert_eq!(
                Error::from(proxy.list_pending().await.unwrap_err()),
                Error::NotAuthorized(action::LIST_PENDING.to_owned()),
                "the list asks for its own action"
            );
            assert_eq!(
                Error::from(proxy.read_pending("/etc/a.pacnew").await.unwrap_err()),
                refused
            );
            let error = proxy.resolve_pending("/etc/a.pacnew", "remove", &[]).await.unwrap_err();
            assert_eq!(Error::from(error), refused);

            let error = proxy.merge_pending("/etc/a.pacnew", b"a", b"b", b"c").await.unwrap_err();
            assert_eq!(Error::from(error), refused);

            let error = proxy.read_pending("").await.unwrap_err();
            assert!(matches!(Error::from(error), Error::InvalidArguments(_)));
            let error = proxy.resolve_pending("/etc/a.pacnew", "keep", &[]).await.unwrap_err();
            assert_eq!(
                Error::from(error),
                Error::InvalidArguments("unknown resolution: keep".to_owned())
            );
            let error = proxy.resolve_pending("/etc/a.pacnew", "remove", b"x").await.unwrap_err();
            assert!(matches!(Error::from(error), Error::InvalidArguments(_)));
        });
        let large = vec![0_u8; usize::try_from(piko_dbus::MAX_PENDING_BYTES).unwrap() + 1];
        assert!(pending::check_resolution(piko_dbus::resolution::MERGE, &large).is_err());
        assert!(pending::check_merge(&large, b"", b"").is_err());
        assert!(pending::check_merge(b"", &large, b"").is_err());
        assert!(pending::check_merge(b"", b"", &large).is_err());
        assert!(pending::check_merge(b"", b"", b"").is_ok());
    }

    /// The names are checked before polkit is asked, and the restart asks for its own action.
    #[test]
    fn the_restart_of_services_asks_for_its_action() {
        let (_server, client) = connect(false, unused_service());
        zbus::block_on(async {
            let proxy = ManagerProxy::new(&client).await.unwrap();
            for names in [&[][..], &[""][..]] {
                let error = Error::from(proxy.restart_services(names).await.unwrap_err());
                assert!(matches!(error, Error::InvalidArguments(_)), "{error:?}");
            }
            let error = proxy.restart_services(&["sshd.service"]).await.unwrap_err();
            assert_eq!(
                Error::from(error),
                Error::NotAuthorized(action::RESTART_SERVICES.to_owned())
            );
        });
    }

    /// A descriptor that is not a regular file is refused: a pipe a caller never closes would
    /// keep the copy waiting.
    #[test]
    fn a_package_file_must_be_a_regular_file() {
        let (_server, client) = connect(true, unused_service());
        let (reader, _writer) = rustix::pipe::pipe().unwrap();
        let error = zbus::block_on(async {
            let proxy = ManagerProxy::new(&client).await.unwrap();
            let descriptor = zbus::Fd::from(reader);
            Error::from(proxy.install_files(&[descriptor], HashMap::new()).await.unwrap_err())
        });
        assert_eq!(
            error,
            Error::InvalidArguments("a package file is not a regular file".to_owned())
        );
        assert!(check_files(Vec::new()).is_err());
    }

    #[test]
    fn a_target_list_is_bounded() {
        let many = vec!["foo".to_owned(); MAX_TARGETS.saturating_add(1)];
        assert!(check_targets(&many).is_err());
        let long = vec!["x".repeat(MAX_TARGET_LEN.saturating_add(1))];
        assert!(check_targets(&long).is_err());
        assert!(check_targets(&[String::new()]).is_err());
        assert!(check_targets(&["foo".to_owned()]).is_ok());
    }

    /// The objects serve the interfaces `piko_dbus` names: the `interface` attribute needs a
    /// literal.
    #[test]
    fn the_objects_serve_the_interfaces_piko_dbus_names() {
        use zbus::object_server::Interface;

        assert_eq!(Manager::name().as_str(), piko_dbus::MANAGER_INTERFACE);
        assert_eq!(TransactionObject::name().as_str(), piko_dbus::TRANSACTION_INTERFACE);
    }

    /// The system files name what the code names: the bus name, the interfaces, and every polkit
    /// action.
    #[test]
    fn the_system_files_match_the_interface() {
        let policy = include_str!("../data/org.manjaro.Piko1.policy");
        for action in action::ALL {
            assert!(policy.contains(&format!("<action id=\"{action}\">")), "{action}");
        }
        let bus_policy = include_str!("../data/org.manjaro.Piko1.conf");
        assert!(bus_policy.contains(&format!("own=\"{}\"", piko_dbus::BUS_NAME)));
        for interface in [piko_dbus::MANAGER_INTERFACE, piko_dbus::TRANSACTION_INTERFACE] {
            assert!(bus_policy.contains(&format!("send_interface=\"{interface}\"")), "{interface}");
        }
        let activation = include_str!("../data/org.manjaro.Piko1.service");
        assert!(activation.contains(&format!("Name={}\n", piko_dbus::BUS_NAME)));
        let unit = include_str!("../data/piko-daemon.service");
        assert!(unit.contains(&format!("BusName={}\n", piko_dbus::BUS_NAME)));
    }
}
