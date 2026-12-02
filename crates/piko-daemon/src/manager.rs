//! The object at `/org/manjaro/Piko1`: one method per kind of transaction.

use std::collections::HashMap;
use std::fs::File;
use std::sync::{Arc, mpsc};

use piko_dbus::{Error, MAX_FILE_SIZE, MAX_FILES, MAX_TARGET_LEN, MAX_TARGETS, action, option};
use piko_net::Cancel;
use piko_txn::ReasonPolicy;
use piko_txn::session::RemovalRequest;
use zbus::{OwnedObjectPath, OwnedVariant, interface, message::Header};

use crate::authority::Authority;
use crate::emitter::Emitter;
use crate::service::Service;
use crate::transaction::{SharedPhase, TransactionObject};
use crate::worker::{InstallOptions, RefreshOptions, Request, UpgradeOptions, Worker};

/// The service's `org.manjaro.Piko1.Manager` object.
pub(crate) struct Manager {
    authority: Authority,
    service: Arc<Service>,
}

impl Manager {
    /// A manager that asks `authority` before each change.
    pub(crate) const fn new(authority: Authority, service: Arc<Service>) -> Self {
        Self { authority, service }
    }

    /// Checks the arguments, that no transaction runs, then the caller's authorization for each
    /// of `actions`, and returns the options.
    ///
    /// In that order: a request the service refuses anyway must not make a user type a
    /// password first. With `auth_admin_keep`, a second action asks nothing more of a user who
    /// just authenticated for the first.
    async fn admit(
        &self,
        header: &Header<'_>,
        actions: &[&str],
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
        for action in actions {
            self.authority.check(header, action).await?;
        }
        Ok(flags)
    }

    /// Serves a transaction object for `request`, owned by the caller of `header`, and starts
    /// its worker. The worker waits for `Start`.
    async fn create(
        &self,
        header: &Header<'_>,
        connection: &zbus::Connection,
        request: Request,
    ) -> Result<OwnedObjectPath, Error> {
        let owner = header.sender().map(|name| name.as_str().to_owned());
        let cancel = Cancel::new();
        let (control, receiver) = mpsc::channel();
        let reservation = self.service.reserve(owner.clone(), cancel.clone(), control.clone())?;
        let path = reservation.path.clone();
        let phase = SharedPhase::new();
        let object = TransactionObject {
            owner: owner.clone(),
            phase: phase.clone(),
            control,
            cancel: cancel.clone(),
        };
        let served = async {
            let emitter = Emitter::new(connection, &path, owner.as_deref())?;
            connection.object_server().at(path.as_str(), object).await?;
            OwnedObjectPath::try_from(path.clone()).map(|path| (emitter, path))
        };
        let (emitter, object_path) = match served.await {
            Ok(served) => served,
            Err(error) => {
                self.service.release(reservation.number);
                return Err(Error::ZBus(error));
            }
        };
        let worker = Worker {
            service: Arc::clone(&self.service),
            connection: connection.clone(),
            reservation,
            phase,
            control: receiver,
            cancel,
            emitter: Arc::new(emitter),
        };
        std::thread::Builder::new()
            .name("piko-transaction".to_owned())
            .spawn(move || worker.run(&request))
            .map_err(|error| {
                Error::Busy(format!("the transaction could not be started: {error}"))
            })?;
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
        let actions = install_actions(&options);
        let flags =
            self.admit(&header, &actions, Some(&targets), &options, &option::INSTALL).await?;
        let request = Request::Install { targets, files: Vec::new(), options: install(&flags) };
        self.create(&header, connection, request).await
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
        let files = check_files(files)?;
        let actions = install_actions(&options);
        let flags = self.admit(&header, &actions, None, &options, &option::INSTALL).await?;
        let request = Request::Install { targets: Vec::new(), files, options: install(&flags) };
        self.create(&header, connection, request).await
    }

    /// Removes the installed packages `targets` names.
    async fn remove(
        &self,
        targets: Vec<String>,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let flags = self
            .admit(&header, &[action::REMOVE], Some(&targets), &options, &option::REMOVE)
            .await?;
        let options = RemovalRequest {
            recursive: flags.has(option::RECURSIVE),
            cascade: flags.has(option::CASCADE),
            nodeps: flags.has(option::NODEPS),
            no_save: flags.has(option::NO_SAVE),
            explain: false,
        };
        self.create(&header, connection, Request::Remove { targets, options }).await
    }

    /// Upgrades every installed package the repositories have moved on from.
    async fn upgrade(
        &self,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let mut actions = vec![action::UPGRADE];
        if asks(&options, option::REFRESH) {
            actions.push(action::REFRESH);
        }
        let flags = self.admit(&header, &actions, None, &options, &option::UPGRADE).await?;
        let options = UpgradeOptions {
            refresh: flags.has(option::REFRESH),
            downgrade: flags.has(option::DOWNGRADE),
        };
        self.create(&header, connection, Request::Upgrade { options }).await
    }

    /// Downloads the repository databases again.
    async fn refresh(
        &self,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let flags =
            self.admit(&header, &[action::REFRESH], None, &options, &option::REFRESH_KEYS).await?;
        let options =
            RefreshOptions { force: flags.has(option::FORCE), files: flags.has(option::FILES) };
        self.create(&header, connection, Request::Refresh { options }).await
    }
}

/// The polkit actions of an install: the refresh action too, when it refreshes first.
fn install_actions(options: &HashMap<String, OwnedVariant>) -> Vec<&'static str> {
    let mut actions = vec![action::INSTALL];
    if asks(options, option::REFRESH) {
        actions.push(action::REFRESH);
    }
    actions
}

/// Whether `options` sets `key` to true. A value of another type is refused later, by
/// [`read_options`].
fn asks(options: &HashMap<String, OwnedVariant>, key: &str) -> bool {
    options.get(key).is_some_and(|value| value.downcast_ref::<bool>().unwrap_or(false))
}

/// The install options `flags` set.
fn install(flags: &Flags) -> InstallOptions {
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
    }
}

/// The package files of an `InstallFiles` call, each checked to be a regular file within
/// [`MAX_FILE_SIZE`].
///
/// Checked before polkit is asked, as the other arguments. A descriptor that is not a regular
/// file could be a pipe a caller never closes, and the copy would never end.
fn check_files(files: Vec<zbus::OwnedFd>) -> Result<Vec<File>, Error> {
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
            Ok(file)
        })
        .collect()
}

/// The options of one call that are set to true.
#[derive(Debug)]
pub(crate) struct Flags(Vec<&'static str>);

impl Flags {
    fn has(&self, key: &str) -> bool {
        self.0.contains(&key)
    }
}

/// Reads `options`: each key must be one of `known`, and each value a boolean.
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
    for key in known {
        let Some(value) = options.get(*key) else { continue };
        let value = value
            .downcast_ref::<bool>()
            .map_err(|_| Error::InvalidArguments(format!("option {key} takes a boolean")))?;
        if value {
            set.push(*key);
        }
    }
    Ok(Flags(set))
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
    use crate::tests::{connect, unused_service};

    /// Calls `Install` with `targets` and `options`, and returns what it answers.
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
        assert_eq!(error, Error::NotAuthorized(action::INSTALL.to_owned()));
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
        service.reserve(None, Cancel::new(), control).unwrap();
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

        // Every key of the method, with a boolean, reaches polkit, which refuses here.
        let options = option::INSTALL.iter().map(|key| (*key, Variant::from(false))).collect();
        assert_eq!(refused(options), Error::NotAuthorized(action::INSTALL.to_owned()));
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
