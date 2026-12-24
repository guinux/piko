# Tasks that the cargo commands do not cover. Run `just --list` to see them.
#
# `install` installs the `piko` command to /usr/bin, its manual pages, its shell completions and
# the system unit that deletes the modules of a kernel that does not run any more.
# Its messages are compiled into it. The daemon recipes install `piko-daemon` and its system files where a package puts them. Use
# them on a test machine: the service runs as root and changes the system.
# The updates recipes install `piko-updates`, which runs as the user, and its user units.
# The gui recipes install `piko-gui`, its desktop file and its icons. Its messages are compiled
# into it too.

set shell := ["bash", "-euo", "pipefail", "-c"]

# The directory the system files go below. Empty: the running system, through sudo. A package
# build sets it to its staging directory, and needs no sudo.
destdir := ""
# The same directory for a recipe that changes its working directory.
absolute_destdir := if destdir == "" { "" } else { absolute_path(destdir) }
sudo := if destdir == "" { "sudo" } else { "" }

data := "crates/piko-daemon/data"
piko_data := "crates/piko/data"
gui_data := "crates/piko-gui/data"
updates_data := "crates/piko-updates/data"
binary := "target/release/piko-daemon"

# Lists the recipes.
default:
    @just --list

# Builds the `piko` command, the service, the check for updates and the graphical frontend in one cargo run, as the
# user who runs `just`.
build *args:
    cargo build --release {{args}} -p piko -p piko-daemon -p piko-gui -p piko-updates

# Copies the texts of `locales/*/system.ftl` into the polkit policy and the desktop file.
translations:
    PIKO_WRITE_TRANSLATIONS=1 cargo test -q -p piko --test translations the_system_files_hold_their_translations

# Installs the `piko` command, the service and the check for updates with their system files, and
# the graphical frontend.
install: build _piko-copy _daemon-copy _updates-copy _gui-copy

# Builds the `piko` command, as the user who runs `just`.
piko-build *args:
    cargo build --release {{args}} -p piko

# Installs the `piko` command, its manual pages, its shell completions and its system unit.
piko-install: piko-build _piko-copy

# The built `piko` command prints the manual pages and the bash completions. With `LC_ALL=C`, the
# machine that builds does not change them. The fish and zsh files ask the installed `piko` for the
# completions, in the language of the user.
# Writes the manual pages and the shell completions below target/share.
piko-assets:
    #!/usr/bin/env bash
    set -euo pipefail
    piko=target/release/piko
    share=target/share
    rm -rf "$share"
    mkdir -p "$share"/{bash-completion/completions,fish/vendor_completions.d,zsh/site-functions,man/man8}
    LC_ALL=C "$piko" __generate bash > "$share/bash-completion/completions/piko"
    install -m644 {{piko_data}}/piko.fish "$share/fish/vendor_completions.d/piko.fish"
    install -m644 {{piko_data}}/_piko "$share/zsh/site-functions/_piko"
    for page in $(LC_ALL=C "$piko" __generate pages); do
        LC_ALL=C "$piko" __generate page "$page" > "$share/man/man8/$page.8"
    done

# Copies the built `piko` command and its files. The recipes above build it first.
_piko-copy: piko-assets
    {{sudo}} install -Dm755 target/release/piko {{destdir}}/usr/bin/piko
    cd target/share && find . -type f -exec {{sudo}} install -Dm644 {} {{absolute_destdir}}/usr/share/{} \;
    {{sudo}} install -Dm644 {{piko_data}}/piko-clean-modules.service {{destdir}}/usr/lib/systemd/system/piko-clean-modules.service
    {{sudo}} install -d {{destdir}}/usr/lib/systemd/system/multi-user.target.wants
    {{sudo}} ln -sfn ../piko-clean-modules.service {{destdir}}/usr/lib/systemd/system/multi-user.target.wants/piko-clean-modules.service

# Removes what `piko-install` installed.
piko-uninstall:
    sudo rm -f /usr/bin/piko \
        /usr/lib/systemd/system/piko-clean-modules.service \
        /usr/lib/systemd/system/multi-user.target.wants/piko-clean-modules.service \
        /usr/share/bash-completion/completions/piko \
        /usr/share/fish/vendor_completions.d/piko.fish \
        /usr/share/zsh/site-functions/_piko \
        /usr/share/man/man8/piko.8* /usr/share/man/man8/piko-*.8*

# Removes the `piko` command, the service, the check for updates and the graphical frontend.
uninstall: piko-uninstall updates-uninstall daemon-uninstall gui-uninstall

# Builds the graphical frontend, as the user who runs `just`.
gui-build *args:
    cargo build --release {{args}} -p piko-gui

# Installs the graphical frontend, its desktop file and its icons.
gui-install: gui-build _gui-copy

# Copies the built frontend, its desktop file and its icons. `gui-install` builds it first.
_gui-copy:
    {{sudo}} install -Dm755 target/release/piko-gui {{destdir}}/usr/bin/piko-gui
    {{sudo}} install -Dm644 {{gui_data}}/org.manjaro.Piko.desktop {{destdir}}/usr/share/applications/org.manjaro.Piko.desktop
    {{sudo}} install -Dm644 {{gui_data}}/org.manjaro.Piko.service {{destdir}}/usr/share/dbus-1/services/org.manjaro.Piko.service
    {{sudo}} install -Dm644 {{gui_data}}/icons/org.manjaro.Piko.svg {{destdir}}/usr/share/icons/hicolor/scalable/apps/org.manjaro.Piko.svg
    {{sudo}} install -Dm644 {{gui_data}}/icons/org.manjaro.Piko-symbolic.svg {{destdir}}/usr/share/icons/hicolor/symbolic/apps/org.manjaro.Piko-symbolic.svg
    {{sudo}} install -Dm644 {{gui_data}}/icons/org.manjaro.Piko-updates-symbolic.svg {{destdir}}/usr/share/icons/hicolor/symbolic/apps/org.manjaro.Piko-updates-symbolic.svg
    @if [ -z "{{destdir}}" ]; then just gui-reload; fi

# A package gets this from the pacman hooks of `desktop-file-utils` and `gtk-update-icon-cache`.
# Makes the desktop read the desktop files and the icons again.
gui-reload:
    sudo update-desktop-database -q /usr/share/applications
    sudo gtk-update-icon-cache -qtf /usr/share/icons/hicolor

# Removes what `gui-install` installed.
gui-uninstall:
    sudo rm -f /usr/bin/piko-gui \
        /usr/share/applications/org.manjaro.Piko.desktop \
        /usr/share/dbus-1/services/org.manjaro.Piko.service \
        /usr/share/icons/hicolor/scalable/apps/org.manjaro.Piko.svg \
        /usr/share/icons/hicolor/symbolic/apps/org.manjaro.Piko-symbolic.svg \
        /usr/share/icons/hicolor/symbolic/apps/org.manjaro.Piko-updates-symbolic.svg
    just gui-reload

# Builds the check for updates, as the user who runs `just`.
updates-build *args:
    cargo build --release {{args}} -p piko-updates

# Installs the check for updates and its user units. `gui-install` installs its icon.
updates-install: updates-build _updates-copy

# Copies the built check for updates and its files. The recipes above build it first.
_updates-copy:
    {{sudo}} install -Dm755 target/release/piko-updates {{destdir}}/usr/lib/piko/piko-updates
    {{sudo}} install -Dm644 {{updates_data}}/org.manjaro.Piko.Updates1.service {{destdir}}/usr/share/dbus-1/services/org.manjaro.Piko.Updates1.service
    {{sudo}} install -Dm644 {{updates_data}}/piko-updates.service {{destdir}}/usr/lib/systemd/user/piko-updates.service
    {{sudo}} install -Dm644 {{updates_data}}/piko-updates-check.service {{destdir}}/usr/lib/systemd/user/piko-updates-check.service
    {{sudo}} install -Dm644 {{updates_data}}/piko-updates-check.timer {{destdir}}/usr/lib/systemd/user/piko-updates-check.timer
    @if [ -z "{{destdir}}" ]; then just updates-reload; fi

# Makes systemd and the session bus of the user read their files again, and stops the program of
# the last install, which runs while updates are available. Then enables the timer of the check,
# which starts the new one.
updates-reload:
    systemctl --user daemon-reload
    -systemctl --user stop piko-updates
    systemctl --user reload dbus
    systemctl --user enable --now piko-updates-check.timer

# Stops the check for updates and removes what `updates-install` installed.
updates-uninstall:
    -systemctl --user disable --now piko-updates-check.timer
    -systemctl --user stop piko-updates
    sudo rm -f /usr/lib/piko/piko-updates \
        /usr/share/dbus-1/services/org.manjaro.Piko.Updates1.service \
        /usr/lib/systemd/user/piko-updates.service \
        /usr/lib/systemd/user/piko-updates-check.service \
        /usr/lib/systemd/user/piko-updates-check.timer
    systemctl --user daemon-reload

# Builds the service, as the user who runs `just`.
daemon-build *args:
    cargo build --release {{args}} -p piko-daemon

# Installs the service and its four system files, then reloads systemd and the bus.
daemon-install: daemon-build _daemon-copy

# Copies the built service and its system files. The recipes above build it first.
_daemon-copy:
    {{sudo}} install -Dm755 {{binary}} {{destdir}}/usr/lib/piko/piko-daemon
    {{sudo}} install -Dm644 {{data}}/org.manjaro.Piko1.conf {{destdir}}/usr/share/dbus-1/system.d/org.manjaro.Piko1.conf
    {{sudo}} install -Dm644 {{data}}/org.manjaro.Piko1.service {{destdir}}/usr/share/dbus-1/system-services/org.manjaro.Piko1.service
    {{sudo}} install -Dm644 {{data}}/piko-daemon.service {{destdir}}/usr/lib/systemd/system/piko-daemon.service
    {{sudo}} install -Dm644 {{data}}/org.manjaro.Piko1.policy {{destdir}}/usr/share/polkit-1/actions/org.manjaro.Piko1.policy
    @if [ -z "{{destdir}}" ]; then just daemon-reload; fi

# Makes systemd and the bus read their files again. polkit reads its actions on its own.
daemon-reload:
    sudo systemctl daemon-reload
    sudo systemctl reload dbus

# Stops the service and removes what `daemon-install` installed.
daemon-uninstall:
    -sudo systemctl stop piko-daemon
    sudo rm -f /usr/lib/piko/piko-daemon \
        /usr/share/dbus-1/system.d/org.manjaro.Piko1.conf \
        /usr/share/dbus-1/system-services/org.manjaro.Piko1.service \
        /usr/lib/systemd/system/piko-daemon.service \
        /usr/share/polkit-1/actions/org.manjaro.Piko1.policy
    -sudo rmdir /usr/lib/piko
    just daemon-reload

# Checks that polkit knows the actions, and that a call starts the service.
daemon-check:
    pkaction --action-id org.manjaro.Piko1.remove --verbose
    busctl --system introspect org.manjaro.Piko1 /org/manjaro/Piko1
    systemctl status --no-pager piko-daemon

# Shows the service's log, and follows it.
daemon-log:
    journalctl -u piko-daemon -f
