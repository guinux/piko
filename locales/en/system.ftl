# The text that other programs show for piko, in the system files a package installs.
# `just translations` writes it into those files.

# The password dialog. polkit shows the message in the dialog, and a tool that lists the actions
# shows the description.
polkit-plan-description = Prepare a package transaction
polkit-plan-message = Authentication is required to prepare a package transaction
polkit-install-description = Install packages
polkit-install-message = Authentication is required to install packages
polkit-remove-description = Remove packages
polkit-remove-message = Authentication is required to remove packages
polkit-upgrade-description = Upgrade the system
polkit-upgrade-message = Authentication is required to upgrade the system
polkit-undo-description = Undo the last package transaction
polkit-undo-message = Authentication is required to undo the last package transaction
polkit-refresh-description = Download the package databases
polkit-refresh-message = Authentication is required to download the package databases
polkit-overwrite-description = Overwrite files that belong to another package
polkit-overwrite-message = Authentication is required to overwrite files that belong to another package
polkit-list-pending-description = List the .pacnew and .pacsave files
polkit-list-pending-message = Authentication is required to list the .pacnew and .pacsave files
polkit-merge-description = Read and resolve the .pacnew and .pacsave files
polkit-merge-message = Authentication is required to read and resolve the .pacnew and .pacsave files
polkit-list-keys-description = List the keys of the package signature keyring
polkit-list-keys-message = Authentication is required to list the keys of the package signature keyring
polkit-restart-services-description = Restart the services that run old versions
polkit-restart-services-message = Authentication is required to restart the services that run old versions

# The entry of the application menu. The keywords are what a user can search for: each one ends
# with a semicolon.
desktop-generic-name = Package Manager
desktop-comment = Install, remove and update the packages of the system
desktop-keywords = package;software;update;install;remove;pacman;repository;
