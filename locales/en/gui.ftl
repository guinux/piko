# The screens of the main window, in the order of the sidebar.
gui-screen-home = Home
gui-screen-updates = Updates
gui-screen-search = Search
gui-screen-installed = Installed
gui-screen-groups = Groups
gui-screen-repositories = Repositories
gui-screen-history = History
gui-screen-merge = .pacnew files
gui-screen-keys = Keys

# The heading of the sidebar section that holds the system screens.
gui-section-system = System

# The text of a screen that shows no content in this version.

# The states every screen goes through.
gui-loading = Reading the system…
gui-system-unreadable = The system cannot be read

# A package row.
gui-badge-installed = Installed

# The selection: the packages the user marks, which one transaction installs or removes.
gui-selection-mark-install = Select { $name } to install it
gui-selection-mark-remove = Select { $name } to remove it
gui-selection-install-count = { $count ->
    [one] One package to install
   *[other] { $count } packages to install
}
gui-selection-remove-count = { $count ->
    [one] One package to remove
   *[other] { $count } packages to remove
}
gui-selection-install = Install…
gui-selection-remove = Remove…
gui-selection-clear = Clear
gui-selection-unmark = Remove { $name } from the selection
gui-selection-holds-installs = The selection holds packages to install. Apply it or clear it first.
gui-selection-holds-removals = The selection holds packages to remove. Apply it or clear it first.
gui-selection-replace = Replace the selection
gui-selection-full = The selection holds { $count } packages. One transaction cannot hold more.

# The button that checks for updates, with no password. It does not change the system.
gui-check = Check for updates
gui-check-runs = Checking for updates…
gui-check-incomplete = The check for updates is incomplete. Updates can be missing from the list.
gui-check-failed = The check for updates did not start: { $reason }

# The item of the main menu that refreshes the databases of the system, with a password.
gui-refresh = Refresh the repositories

# The home screen: the state of the system, what waits for the user, the last transactions, and
# how many packages are installed.
gui-home-see-updates = See the updates
gui-home-attention = Needs attention
gui-home-transaction = The last transaction did not complete
gui-home-problems = { $count ->
    [one] One problem found while reading the system
   *[other] { $count } problems found while reading the system
}
gui-home-problems-more = { $count ->
    [one] and one more
   *[other] and { $count } more
}
gui-home-databases = Repository databases to check
gui-home-unreadable = { $count ->
    [one] One repository cannot be opened
   *[other] { $count } repositories cannot be opened
}
gui-home-pending = { $count ->
    [one] One configuration file to review
   *[other] { $count } configuration files to review
}
gui-home-pending-detail = Packages left .pacnew or .pacsave files.
gui-home-orphans = { $count ->
    [one] One orphan package
   *[other] { $count } orphan packages
}
gui-home-orphans-detail = { $size } on the disk
gui-home-orphans-unknown = The orphan packages cannot be found
gui-home-recent = Recent activity
gui-home-history = Show the history
gui-home-installed = Installed packages
gui-home-all = { $count ->
    [one] package
   *[other] packages
}
gui-home-explicit = { $count ->
   *[other] explicit
}
gui-home-foreign = { $count ->
   *[other] foreign
}

# The updates screen.
gui-updates-count = { $count ->
    [one] One update is available
   *[other] { $count } updates are available
}
gui-updates-summary-grow = { $download } to download · { $change } more on the disk
gui-updates-summary-shrink = { $download } to download · { $change } freed on the disk
gui-updates-all = Update all
gui-updates-group = { $count ->
    [one] { $count } package
   *[other] { $count } packages
} · { $size }
gui-updates-more = { $count ->
    [one] Show one more update
   *[other] Show { $count } more updates
}
gui-updates-none = The system is up to date
gui-updates-none-found = No updates found
gui-updates-unchecked = { $count ->
    [one] The database of { $names } cannot be opened, so its updates are not known.
   *[other] The databases of { $names } cannot be opened, so their updates are not known.
}
gui-updates-held = { $count ->
    [one] One update ignored: { $updates }
   *[other] { $count } updates ignored: { $updates }
}
gui-updates-held-details = Details
gui-held-title = { $count ->
    [one] Update ignored
   *[other] Updates ignored
}
gui-held-package = { $name } { $from } → { $to }: IgnorePkg = { $pattern }
gui-held-group = { $name } { $from } → { $to }: IgnoreGroup = { $pattern }
gui-held-group-via = { $name } { $from } → { $to }: IgnoreGroup = { $pattern }, through its group { $group }
gui-held-other = { $name } { $from } → { $to }: { $reason }
gui-held-close = Close
gui-updates-failed = The updates cannot be found
gui-updates-dated-today = The newest repository database dates from today at { $time }.
gui-updates-dated-yesterday = The newest repository database dates from yesterday at { $time }.
gui-updates-dated = { $days ->
    [one] The newest repository database dates from { $date }, { $days } day ago.
   *[other] The newest repository database dates from { $date }, { $days } days ago.
}
gui-updates-stale = { $count ->
    [one] The database of { $names } is more than { $days } days old. Check for updates to see the recent ones.
   *[other] The databases of { $names } are more than { $days } days old. Check for updates to see the recent ones.
}
gui-updates-future = { $count ->
    [one] The database of { $names } is dated in the future. Check the clock of the system.
   *[other] The databases of { $names } are dated in the future. Check the clock of the system.
}
gui-updates-refreshed-today = The repositories were last refreshed today at { $time }, by { $tool }.
gui-updates-refreshed-yesterday = The repositories were last refreshed yesterday at { $time }, by { $tool }.
gui-updates-refreshed = { $days ->
    [one] The repositories were last refreshed on { $date }, { $days } day ago, by { $tool }.
   *[other] The repositories were last refreshed on { $date }, { $days } days ago, by { $tool }.
}
gui-updates-refresh-failed = { $count ->
    [one] The last refresh could not check the { $names } repository. Updates from it can be missing from the list.
   *[other] The last refresh could not check the { $names } repositories. Updates from them can be missing from the list.
}

# The menu that sorts a list of packages.
gui-sort = Sort
gui-sort-name = Name
gui-sort-size = Size
gui-sort-date = Install date
gui-sort-installed = Installed first
gui-sort-repository = Repository

# The installed screen.
gui-installed-filter = Filter the installed packages
gui-installed-mark-orphans = { $count ->
    [one] Remove the orphan
   *[other] Remove the { $count } orphans
}
gui-installed-all = All
gui-installed-explicit = Explicit
gui-installed-none = No package is installed

# The search screen.
gui-search-placeholder = Search the packages
gui-search-start = Search for packages
gui-search-none = No package matches

# The repositories screen.
gui-repositories-title = Repositories
gui-repositories-summary = { $packages ->
    [one] { $packages } package
   *[other] { $packages } packages
} · { $servers ->
    [one] { $servers } server
   *[other] { $servers } servers
}
gui-repositories-none = No repository is configured
gui-repositories-back = Back to the repositories
gui-repositories-filter = Filter the packages of this repository
gui-repositories-packages = { $count ->
    [one] { $count } package
   *[other] { $count } packages
}
gui-repositories-empty = This repository has no package

# The groups screen.
gui-groups-title = Package groups
gui-groups-filter = Filter the groups
gui-groups-no-match = No group matches
gui-groups-summary = { $packages ->
    [one] { $packages } package
   *[other] { $packages } packages
}, { $installed } installed · { $repositories }
gui-groups-none = No group
gui-groups-none-detail = No package of the repositories belongs to a group.
gui-groups-back = Back to the groups
gui-groups-members-filter = Filter the packages of this group
gui-groups-members = { $count ->
    [one] { $count } package
   *[other] { $count } packages
}, { $installed } installed
gui-groups-members-held = { $count ->
    [one] { $count } package
   *[other] { $count } packages
}, { $installed } installed, { $held } ignored
gui-groups-install = Install the group
gui-groups-install-detail = { $count ->
    [one] Select its package that is not installed
   *[other] Select its { $count } packages that are not installed
}
gui-groups-install-none = Each package of the group is installed, or ignored
gui-groups-remove = Remove the group
gui-groups-remove-detail = { $count ->
    [one] Select its installed package
   *[other] Select its { $count } installed packages
}
gui-groups-remove-none = No package of the group is installed

# Why an install that names a package would install nothing.
gui-held-back-package = Ignored by IgnorePkg = { $pattern }
gui-held-back-group = Ignored by IgnoreGroup = { $pattern }
gui-held-back-group-via = Ignored by IgnoreGroup = { $pattern }, through its group { $group }
gui-held-back-other = Ignored by { $reason }
gui-held-back-usage = The Usage directive of the repositories that hold it does not allow installing it
gui-held-back-missing = No repository provides it

# The history screen.
gui-history-filter-all = All
gui-history-filter-install = Installs
gui-history-filter-update = Updates
gui-history-filter-removal = Removals
gui-history-filter-incident = Incidents
gui-history-none = No transaction is recorded
gui-history-none-kept = No transaction matches these filters
gui-history-search = Filter by package name
gui-history-failed = The history cannot be read
gui-history-older = Only the last { $count } transactions show here. `piko history --all` shows the older ones too.
gui-history-today = Today
gui-history-yesterday = Yesterday
gui-history-unknown-day = Unknown date
gui-history-when = { $date } at { $time } · { $tool }
gui-history-when-unknown = Unknown date · { $tool }
gui-history-tool-application = piko, from the application
gui-history-tool-terminal = piko, in a terminal
gui-history-title-install = { $others ->
    [0] Install { $name }
    [one] Install { $name } and 1 other package
   *[other] Install { $name } and { $others } other packages
}
gui-history-title-update = { $count ->
    [one] Update of 1 package
   *[other] Update of { $count } packages
}
gui-history-title-removal = { $others ->
    [0] Remove { $name }
    [one] Remove { $name } and 1 other package
   *[other] Remove { $name } and { $others } other packages
}
gui-history-title-other = No package changed
gui-history-title-undo = Package changes undone
gui-history-installed = { $count } installed
gui-history-upgraded = { $count } upgraded
gui-history-downgraded = { $count } downgraded
gui-history-removed = { $count } removed
gui-history-no-change = No change
gui-history-failed-badge = Failed
gui-history-failed-title = The transaction failed
gui-history-cancelled = Cancelled
gui-history-cancelled-title = Cancelled on request
gui-history-cancelled-detail = The transaction stopped between two steps. The changes below ran before it stopped.
gui-history-interrupted = Interrupted
gui-history-interrupted-title = Interrupted before its end
gui-history-interrupted-detail = The process stopped before the end of the transaction. The changes below ran before it stopped.
gui-history-changes = Changes
gui-history-command = Command
gui-history-hooks = Hooks
gui-history-left = .pacnew and .pacsave files left
gui-history-undone = Undone
# The button that undoes a transaction. It names what happens to the packages: nobody must take it for
# a restore of the system. The first text is for an undo that does several things.
gui-history-undo = Undo these package changes…
gui-history-undo-resume = Resume the interrupted operation…
gui-history-undo-upgrade = { $count ->
    [one] Upgrade this package again…
   *[other] Upgrade these { $count } packages again…
}
gui-history-undo-downgrade = { $count ->
    [one] Downgrade this package…
   *[other] Downgrade these { $count } packages…
}
gui-history-undo-remove = { $count ->
    [one] Remove this package…
   *[other] Remove these { $count } packages…
}
gui-history-undo-reinstall = { $count ->
    [one] Reinstall this package…
   *[other] Reinstall these { $count } packages…
}
gui-history-undo-note = Installs the previous versions of the packages again.
gui-history-undo-refused = This transaction cannot be undone: { $reason }.
gui-history-undo-later = To undo this transaction, undo the newer ones first.
gui-change-installed = installed
gui-change-reinstalled = reinstalled
gui-change-upgraded = upgraded
gui-change-downgraded = downgraded
gui-change-removed = removed

# The details of a package.
gui-details-update = Update
gui-details-in-repository = { $version } in { $repository }
gui-details-reason = Install reason
gui-details-back = Back
gui-details-back-to-list = Back to the list
gui-details-close = Close the details
gui-details-why = Why is it installed?
gui-why-required-by = Required by
gui-why-optional-for = Optional for
gui-why-only-required-by = Required only by packages that no explicitly installed package needs:
gui-why-nothing = Nothing requires it
gui-reason-explicit = Installed explicitly
gui-reason-dependency = Installed as a dependency
gui-details-licenses = Licenses
gui-details-groups = Groups
gui-details-show-group = Show the group { $group }
gui-details-depends = Depends on
gui-details-optional = Optional dependencies
gui-details-required-by = Required by
gui-details-required-by-incomplete = This list may be incomplete
gui-details-provides = Provides
gui-details-download-size = Download size
gui-details-installed-size = Installed size
gui-details-packager = Packager
gui-details-build-date = Build date
gui-details-install-date = Install date
gui-details-unreadable = The description of this package cannot be read

# The search filters.
gui-search-filters = Show the filters
gui-search-all-repositories = All repositories
gui-search-installed-only = Installed only
gui-search-count = { $count ->
    [one] { $count } result
   *[other] { $count } results
}

# The details of a package: header, tabs and sections.
gui-details-none = Select a package
gui-details-gone = This package is no longer in the database it was in
gui-details-website = Website
gui-details-install = Install
gui-details-remove = Remove
gui-details-reinstall = Reinstall
gui-details-selected = Selected
gui-details-meta-available = { $version } · { $repository } · { $architecture } · not installed
gui-details-meta-other = { $version } · { $repository } · { $architecture } · { $installed } installed
gui-details-meta-installed = { $version } · { $repository } · { $architecture } · installed
gui-details-meta-local = { $version } · { $architecture } · installed, in no repository
gui-details-overview = Overview
gui-details-dependencies = Dependencies
gui-details-files = Files
gui-details-files-none = This package installs no file
gui-details-files-none-kept = No file matches this filter
gui-details-files-filter = Filter the files
gui-details-files-unreadable = The files cannot be read
gui-details-satisfied = Installed
gui-details-conflicts = Conflicts
gui-details-conflicts-none = none

# The kinds of installed packages: the filter, with and without its count, and the badges.
gui-installed-orphan = Orphans
gui-installed-foreign = Foreign
gui-installed-all-count = All { $count }
gui-installed-explicit-count = Explicit { $count }
gui-installed-orphan-count = Orphans { $count }
gui-installed-foreign-count = Foreign { $count }
gui-installed-orphans-unknown = The orphans cannot be found: { $reason }
gui-badge-orphan = Orphan
gui-badge-foreign = Foreign

# The menu of the sidebar.
gui-menu = Main menu
gui-menu-install-files = Install package files…
gui-menu-about = About piko
gui-preferences = Preferences
gui-preferences-updates = Updates
gui-preferences-check = Check automatically
gui-preferences-check-details = After login, then every day.
gui-preferences-check-missing = piko-updates, which checks for updates, is not installed.
gui-preferences-check-unknown = systemd does not give the state of the check: { $reason }
gui-preferences-check-failed = The automatic check was not changed: { $reason }
gui-preferences-check-global = The check stays on: it is enabled for every user of the system.
gui-about-comments = Install, remove and update the packages of the system
gui-about-license = piko is distributed under the Apache License 2.0 or the MIT license, at your choice.
gui-shortcuts = Keyboard shortcuts
gui-shortcuts-general = General
gui-shortcuts-packages = Packages
gui-shortcuts-screens = Screens
gui-shortcut-search = Search for packages
gui-shortcut-install-files = Install package files
gui-shortcut-close = Close the window
gui-shortcut-quit = Quit
gui-shortcut-mark = Mark the selected package
gui-shortcut-mark-range = Mark every package from the last one marked (also Shift and a click)
gui-shortcut-apply = Apply the selection
gui-shortcut-back = Go back in the details
gui-files-title = Install package files
gui-files-accept = Install
gui-files-filter = Package files

# The transaction screen.
gui-transaction-title = Transaction
gui-transaction-authorizing = The service asks for your authorization.
gui-transaction-planning = The service plans the transaction.
gui-transaction-copying = The service copies the package files: { $done } of { $total }.
gui-transaction-cancel = Cancel
gui-transaction-background = Continue in the background
gui-transaction-cancelling = Cancelling the transaction…
gui-commit-not-authorized = The authorization was refused. Nothing changed.
gui-transaction-unreadable = The service sent a message that this version cannot read.
gui-call-failed = The service did not accept the request: { $reason }

# The title of a request.
gui-request-install-one = Install { $name }
gui-request-install = { $count ->
    [one] Install { $count } package
   *[other] Install { $count } packages
}
gui-request-install-files = { $count ->
    [one] Install { $count } package file
   *[other] Install { $count } package files
}
gui-request-remove-one = Remove { $name }
gui-request-remove = { $count ->
    [one] Remove { $count } package
   *[other] Remove { $count } packages
}
gui-request-upgrade = Update the system
gui-request-undo = Undo the last package changes
gui-undo-subject = this undoes the transaction of { $date } at { $time }

# The plan to review.
gui-plan-summary = { $install ->
    [0] Nothing to install
    [one] { $install } package to install
   *[other] { $install } packages to install
}, { $upgrade ->
    [0] nothing to update
    [one] { $upgrade } package to update
   *[other] { $upgrade } packages to update
}, { $downgrade ->
    [0] {""}
    [one] { $downgrade } package to downgrade, {""}
   *[other] { $downgrade } packages to downgrade, {""}
}{ $reinstall ->
    [0] {""}
    [one] { $reinstall } package to reinstall, {""}
   *[other] { $reinstall } packages to reinstall, {""}
}{ $remove ->
    [0] nothing to remove.
    [one] { $remove } package to remove.
   *[other] { $remove } packages to remove.
}
gui-plan-tile-install = To install
gui-plan-tile-upgrade = To update
gui-plan-tile-downgrade = To downgrade
gui-plan-tile-reinstall = To reinstall
gui-plan-tile-remove = To remove
gui-plan-tile-download = To download
gui-plan-tile-disk = On the disk
gui-plan-disk-grows = +{ $size }
gui-plan-disk-shrinks = −{ $size }
gui-plan-disk-same = No change
gui-plan-upgrade-review = This update differs from the list of updates. Check it before you apply it.
gui-plan-undo-scope = Only the packages change. Your settings, your data and what scriptlets did do not go back to an earlier state.
gui-plan-notes = Notes
gui-plan-warnings = Warnings
gui-plan-held-title = { $count ->
    [one] The plan removes { $count } package that HoldPkg protects
   *[other] The plan removes { $count } packages that HoldPkg protects
}
gui-plan-install = To install
gui-plan-upgrade = To update
gui-plan-downgrade = To downgrade
gui-plan-reinstall = To reinstall
gui-plan-remove = To remove
gui-plan-group = { $count ->
    [one] { $count } package
   *[other] { $count } packages
} · { $size }
gui-plan-count = { $count ->
    [one] { $count } package
   *[other] { $count } packages
}
gui-plan-reason-required = required by { $package }
gui-plan-reason-replaces = replaces { $package }
gui-plan-reason-replaced = replaced by { $package }
gui-plan-reason-conflicts = conflicts with { $package }
gui-plan-more = { $count ->
    [one] Show one more package
   *[other] Show { $count } more packages
}
gui-plan-recursive = Also remove the dependencies nothing else needs
gui-plan-reason-cascaded = needs { $package }, which is removed
gui-plan-reason-unneeded = no longer needed
gui-plan-reason-blocking = in the way of the request
gui-plan-install-apply = Apply
gui-plan-upgrade-apply = Update
gui-plan-undo-apply = Undo these changes
gui-plan-undo-upgrade = Upgrade
gui-plan-undo-downgrade = Downgrade
gui-plan-undo-reinstall = Reinstall
gui-plan-remove-apply = Remove
gui-held-confirm-title = { $count ->
    [one] Remove a protected package?
   *[other] Remove { $count } protected packages?
}
gui-held-confirm-body = HoldPkg protects these packages: { $names }. The system can stop working without them.
gui-held-confirm-apply = Remove them

# The progress of a transaction.
gui-progress-starting = Starting the transaction
gui-progress-downloading = Downloading the packages
gui-progress-verifying = Checking the signatures and the integrity
gui-progress-conflicts = Checking the file conflicts
gui-progress-disk-space = Checking the disk space
gui-progress-hooks = Running the hooks
gui-progress-installing = Installing { $name }
gui-progress-upgrading = Updating { $name }
gui-progress-downgrading = Downgrading { $name }
gui-progress-reinstalling = Reinstalling { $name }
gui-progress-removing = Removing { $name }
gui-progress-syncing = { $count ->
    [one] Writing { $count } package to the disk
   *[other] Writing { $count } packages to the disk
}
gui-progress-download-detail = { $done } of { $total } · { $percent } %
gui-progress-step-detail = { $done } of { $total } · { $percent } %
gui-progress-steps = Steps
gui-progress-log = Log
gui-progress-no-cancel = The transaction writes to the disk: it cannot be cancelled now.
gui-log-hook = ({ $index }/{ $total }) { $hook }
gui-log-scriptlet = { $package }: { $kind }
gui-log-scriptlet-failed = { $package }: { $kind } failed

# The steps of a transaction.
gui-stage-resolve = Dependency resolution
gui-stage-resolve-detail = { $count ->
    [one] { $count } step planned
   *[other] { $count } steps planned
}
gui-stage-download = Download
gui-stage-verify = Signatures and integrity
gui-stage-conflicts = File conflicts
gui-stage-disk-space = Disk space
gui-stage-commit = Installation
gui-stage-hooks = Hooks
gui-stage-pending = Waiting
gui-stage-running = In progress
gui-stage-passed = No problem
gui-stage-skipped = Not necessary
gui-stage-nothing-to-download = Nothing to download
gui-stage-download-detail = { $count ->
    [one] { $count } file
   *[other] { $count } files
} · { $size }
gui-stage-count = { $done } of { $total }
gui-stage-commit-detail = { $name } · { $done } of { $total }
gui-stage-hooks-detail = { $count ->
    [one] { $count } hook
   *[other] { $count } hooks
}

# A refresh of the repositories.
gui-refresh-title = Refreshing the repositories
gui-refresh-detail = piko downloads the database of each repository and checks its signature.
gui-refresh-note = A database that cannot be downloaded or checked is kept as it was.
gui-refresh-waiting = Waiting
gui-refresh-downloading = Downloading
gui-refresh-downloading-size = Downloading · { $size }
gui-refresh-checking = Checking
gui-refresh-updated = Updated
gui-refresh-up-to-date = Up to date
gui-refresh-kept = Current database kept: those of the servers are older
gui-refresh-failed = Failed

# The end of a transaction.
gui-end-installed-one = { $name } is installed
gui-end-installed = { $count ->
    [one] { $count } package is installed
   *[other] { $count } packages are installed
}
gui-end-removed-one = { $name } is removed
gui-end-removed = { $count ->
    [one] { $count } package is removed
   *[other] { $count } packages are removed
}
gui-end-upgraded = The system is up to date
gui-end-undone = { $count ->
    [one] The previous version of the package is installed again
   *[other] The previous versions of the packages are installed again
}
gui-end-undone-removed = { $count ->
    [one] The added package is removed
   *[other] The added packages are removed
}
gui-end-refreshed = The repositories are refreshed
gui-end-refreshed-detail = { $count ->
    [one] { $count } repository was checked.
   *[other] { $count } repositories were checked.
}
gui-end-summary = { $install ->
    [one] { $install } package installed
   *[other] { $install } packages installed
}, { $upgrade ->
    [one] { $upgrade } updated
   *[other] { $upgrade } updated
}, { $downgrade ->
    [0] {""}
    [one] { $downgrade } downgraded, {""}
   *[other] { $downgrade } downgraded, {""}
}{ $reinstall ->
    [0] {""}
   *[other] { $reinstall } reinstalled, {""}
}{ $remove ->
    [one] { $remove } removed
   *[other] { $remove } removed
}, { $hooks ->
    [one] { $hooks } hook run.
   *[other] { $hooks } hooks run.
}
gui-end-nothing = Nothing to do
gui-end-nothing-detail = The system already has what you asked for.
gui-end-expired = The transaction was not applied
gui-end-expired-detail = The piko service had no answer in time, or was asked to stop. No package changed.
gui-end-refused = The transaction is refused
gui-end-refused-detail = Nothing changed on the system.
gui-end-unchanged = The transaction stopped
gui-end-unchanged-detail = Nothing changed on the system.
gui-end-cancelled = The transaction is cancelled
gui-end-cancelled-detail = The transaction stopped between two steps. The history shows the changes that ran before it stopped.
gui-end-part-way = The transaction stopped part way
gui-end-part-way-detail = Some packages changed, and others did not. Read the messages below before you continue.
gui-end-incomplete = The refresh is incomplete
gui-end-incomplete-detail = A repository could not be refreshed. No package changed.
gui-end-other = The transaction ended: { $outcome }
gui-end-duration = Duration
gui-end-downloaded = Downloaded
gui-end-disk = Disk space
gui-end-databases = Repositories
gui-end-errors = Errors
gui-end-facts = Details
gui-end-remedies = What to do
gui-end-warnings = Warnings
gui-end-notes = Notes
gui-end-scriptlets = Scriptlets that failed
gui-end-optional = Optional dependencies of { $name }
gui-end-done = Done
gui-end-history = See the history
gui-end-restart = Restart advised
gui-end-restart-detail = The system runs the old version of { $packages } until it restarts.
gui-services-stale = { $count ->
    [one] One service still runs the old version
   *[other] { $count } services still run the old version
}
gui-services-restart = Restart
gui-services-restarting = The services restart
gui-services-restarted = The restarted services run the new version
gui-services-failed = Some services did not start again
gui-services-not-restarted = The services still run the old version
gui-end-pending = { $count ->
    [one] One configuration file to review
   *[other] { $count } configuration files to review
}
gui-end-pending-pacnew = New version shipped by the package, beside your changed file
gui-end-pending-pacsave = Your changed version, kept when the package was removed
gui-end-pending-show = Review
gui-end-close = Close
gui-end-copy = Copy the report
gui-duration-seconds = { $seconds } s
gui-duration-minutes = { $minutes } min { $seconds } s

# Closing the window while a transaction runs on its own, and the notification of its end.
gui-background-title = A transaction is running
gui-background-body = If you close the window, the transaction continues in the background. A notification tells you when it ends.
gui-background-keep = Keep the window
gui-background-close = Close the window
gui-notification-see-history = The history of piko shows what the transaction changed.

# The service could not be asked, or stopped.
gui-failed-not-authorized = The authorization was refused
gui-failed-dismissed = The authentication was cancelled
gui-failed-nothing-changed = Nothing changed on the system.
gui-failed-unavailable = The piko service is not available
gui-failed-stopped = The piko service stopped before the end of the transaction
gui-failed-stopped-detail = If the transaction had started to change the system, it is not finished: run `piko report` to see how to finish it.
gui-failed-stopping = The piko service is stopping
gui-failed-stopping-detail = Nothing changed on the system. Try again in a moment.
gui-failed-file = The package file { $path } cannot be opened
gui-failed-other = The service cannot run the transaction
gui-failed-retry = Try again

# The dialogs of a transaction.
gui-question-provider = Choose a provider
gui-question-provider-body = More than one package provides { $relation }. Choose the package to install.
gui-question-group = Install the group { $group }
gui-question-group-body = Choose the packages of the group to install.
gui-question-other = The service asks a question: { $kind }
gui-question-cancel = Cancel
gui-question-choose = Choose
gui-locked-title = Another transaction is in progress
gui-locked-busy = The piko service runs another transaction. Wait until it ends, then try again.
gui-locked-file = Another program holds the lock of the package database ({ $path }). Wait until it ends, then try again.
gui-locked-cancel = Cancel

# The keys screen.
gui-keys-unavailable = The keys cannot be listed
gui-keys-unreadable = The keyring { $path } cannot be read
gui-keys-none = The keyring holds no key
gui-keys-none-detail = Run piko key init, then piko key populate, as root.
gui-keys-ready = Keyring ready
gui-keys-ready-detail = The local key is present. { $vendors ->
    [one] One master key is trusted
   *[other] { $vendors } master keys are trusted
}, and { $valid ->
    [one] one other key is valid.
   *[other] { $valid } other keys are valid.
}
gui-keys-not-ready = The keyring has no local key
gui-keys-not-ready-detail = No key can be trusted without it. Run piko key init, then piko key populate, as root.
gui-keys-count = { $count ->
    [one] One key
   *[other] { $count } keys
}
gui-keys-more = { $count ->
    [one] Show one more key
   *[other] Show { $count } more keys
}
gui-keys-group-added = Keys you added
gui-keys-group-added-detail = Signed by the local key, and named by no distribution keyring.
gui-keys-group-vendor = Master keys of { $keyring }
gui-keys-group-vendor-detail = Named by { $keyring }-trusted, and signed by the local key.
gui-keys-group-local = The keyring's own key
gui-keys-group-local-detail = Created when the keyring was initialized. It signs the keys the keyring trusts.
gui-keys-group-other = Packager keys and other keys
gui-keys-group-other-detail = A packager key is valid when the master keys certify it.
gui-keys-origin-local = the keyring's own key
gui-keys-origin-vendor = master key of { $keyring }
gui-keys-origin-added = added and signed locally
gui-keys-origin-other = valid through the certifications of other keys
gui-keys-revoked = Revoked
gui-keys-expired = Expired
gui-keys-disabled = Disabled
gui-keys-signed-locally = Signed locally
gui-keys-full-trust = Full trust
gui-keys-valid = Valid
gui-keys-not-valid = Not valid
gui-keys-trust-ultimate = Ultimate
gui-keys-trust-full = Full
gui-keys-trust-marginal = Marginal
gui-keys-trust-never = Never
gui-keys-trust-undefined = Undefined
gui-keys-trust-unknown = Unknown
gui-keys-fingerprint = Fingerprint
gui-keys-validity = Validity
gui-keys-owner-trust = Owner trust
gui-keys-algorithm = Algorithm
gui-keys-created = Created
gui-keys-expires = Expires
gui-keys-never = Never
gui-keys-state = State
gui-keys-identity = Other identity

# The .pacnew screen.
gui-merge-unavailable = The pending files cannot be listed
gui-merge-none = No pending file
gui-merge-none-detail = No package left a .pacnew or a .pacsave file.
gui-merge-identical = { $count ->
    [one] One pending file is identical to your version: removing it loses nothing.
   *[other] { $count } pending files are identical to your version: removing them loses nothing.
}
gui-merge-remove-identical = Remove the identical files
gui-merge-failed = The file was not changed
gui-merge-unreadable = This pair cannot be read. The note under the list says why.
gui-merge-tag-missing = Installed file missing
gui-merge-tag-unreadable = Unreadable
gui-merge-detail-missing = The installed file is gone. Only the pending file is left.
gui-merge-detail-binary = These files are not text. Keep one or the other as a whole.
gui-merge-detail-identical = Both files hold the same bytes. Removing the pending file loses nothing.
gui-merge-detail-pacnew = { $file } is the version of { $package } { $version }.
gui-merge-detail-pacsave = { $file } is your former version, saved by { $package } { $version }.
gui-merge-detail-protected = This file holds data of this system that no package has, so Piko never replaces it. Make the changes you want by hand, with vipw or vigr for the accounts and the groups.
gui-merge-too-many = { $count } differences are too many to show here. Keep one file as a whole, or merge them with piko merge.
gui-merge-too-many-protected = { $count } differences are too many to show here.
gui-merge-tally-conflicts = { $count ->
    [one] conflict to settle
   *[other] conflicts to settle
}
gui-merge-tally-theirs = { $count ->
    [one] change of the package
   *[other] changes of the package
}
gui-merge-tally-ours = { $count ->
    [one] change of yours, kept
   *[other] changes of yours, kept
}
gui-merge-tally-differences = { $count ->
    [one] difference to settle
   *[other] differences to settle
}
gui-merge-side-base = original version
gui-merge-side-ours = your version
gui-merge-side-theirs = new version
gui-merge-side-installed = installed version
gui-merge-side-saved = saved version
gui-merge-conflict = Conflict
gui-merge-line = Line { $line }
gui-merge-choose-side = Line { $line }: { $side }
gui-merge-from-package = From the package
gui-merge-from-you = Yours
gui-merge-from-both = Both
gui-merge-merged = Changes merged on their own
gui-merge-no-line = (no line)
gui-merge-keep = Keep my version
gui-merge-take = Take the new version
gui-merge-remove-pacsave = Remove the saved copy
gui-merge-restore-pacsave = Restore the saved copy
gui-merge-remove-pending = Remove the pending file
gui-merge-tag-removable = Can be removed
gui-merge-tag-review = To review
gui-merge-options = What to keep?
gui-merge-recommended = Recommended
gui-merge-option-merge = Merge
gui-merge-option-merge-changes = Keeps { $ours ->
    [0] your file
    [one] your change
   *[other] your { $ours } changes
} and adds { $theirs ->
    [0] the shared lines
    [one] the change
   *[other] the { $theirs } changes
} of the package.
gui-merge-option-conflicts = { $count ->
    [0] No conflict to settle.
    [one] One conflict to settle below.
   *[other] { $count } conflicts to settle below.
}
gui-merge-option-merge-differences = No original version is in the cache: for each difference below, choose the version to keep.
gui-merge-option-remove = Removes { $file }.
gui-merge-option-take = Replaces your file. Your changes are lost.
gui-merge-option-restore = Replaces the installed file with this copy. The changes of the installed file are lost.
gui-merge-conflicts-heading = For each conflict, choose the version to keep
gui-merge-preview = Show the resulting file
gui-merge-preview-pending = { $count ->
    [one] Settle the last conflict to see the resulting file.
   *[other] Settle the { $count } conflicts left to see the resulting file.
}
gui-merge-apply = Apply
gui-merge-bar-choose = Choose what to keep
gui-merge-bar-no-conflict = No conflict to settle
gui-merge-bar-conflicts = { $decided } of { $total } { $total ->
    [one] conflict
   *[other] conflicts
} settled
gui-merge-bar-differences = { $decided } of { $total } { $total ->
    [one] difference
   *[other] differences
} settled

# The paths that refused a transaction.
gui-conflicts-title = Conflicting files
gui-conflicts-count = { $count ->
    [one] One file
   *[other] { $count } files
}
gui-conflicts-more = { $count ->
    [one] Show one more file
   *[other] Show { $count } more files
}
gui-conflicts-target = also shipped by { $package }
gui-conflicts-unowned = owned by no package
gui-conflicts-owned = owned by { $package }
gui-conflicts-unreachable = { $path } is a link or not a directory
gui-conflicts-overwrite = Overwrite these files
gui-conflicts-overwrite-detail = { $count ->
    [one] The package replaces the file listed above, and no other.
   *[other] The packages replace the { $count } files listed above, and no other.
}
gui-conflicts-overwrite-button = Overwrite and retry…
gui-conflicts-confirm = Overwrite the files on the disk?
gui-conflicts-confirm-detail = { $count ->
    [one] The file listed is replaced, and what it holds is lost. An administrator password is asked each time.
   *[other] The { $count } files listed are replaced, and what they hold is lost. An administrator password is asked each time.
}
gui-cascade = Remove the packages that need them
gui-cascade-detail = The plan lists them before anything is removed.
gui-cascade-button = Include them in the plan
gui-broken-links = Continue anyway
gui-broken-links-detail = The packages above stop working until an update brings a version that agrees.
gui-broken-links-button = Continue and retry
# Replaces txn-remedy-update, which names a command. $screen is gui-screen-updates.
gui-remedy-update = The usual remedy is to update the whole system from the “{ $screen }” screen
# Replaces txn-remedy-refresh, which names a command. $action is gui-refresh.
gui-remedy-refresh = Choose “{ $action }” in the main menu to download what is missing or damaged
gui-merge-choose = Choose a file
gui-merge-choose-detail = A package shipped a new version of a configuration file you changed. Choose a file to compare the two versions and decide what to keep. Reading the two files asks for an administrator password.

# One problem a read of the system went past. $database is the name of a database, such as core
# or local. $problem is a db-diagnostic message.
gui-system-problem = { $database }: { $problem }
