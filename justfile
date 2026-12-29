# Tasks that the cargo commands do not cover. Run `just --list` to see them.
#
# `build`, `install`, `copy` and `uninstall` act on everything. The same recipes with a prefix act
# on one part. The messages of each program are compiled into it.
#
# - `piko-`: the `piko` command, its manual pages and its shell completions.
# - `daemon-`: `piko-daemon` and its system files. Use them on a test machine: the service runs as
#   root and changes the system.
# - `updates-`: `piko-updates`, which runs as the user, and its user units.
# - `gui-`: `piko-gui`, its desktop file and its icons.
#
# A `copy` recipe installs what is already built: a package builds first, then copies.

set shell := ["bash", "-euo", "pipefail", "-c"]

# The directory the system files go below. Empty: the running system, through sudo. A package
# build sets it to its staging directory, and needs no sudo.
destdir := ""
# The same directory for a recipe that changes its working directory.
absolute_destdir := if destdir == "" { "" } else { absolute_path(destdir) }
sudo := if destdir == "" { "sudo" } else { "" }

piko_data := "crates/piko/data"
daemon_data := "crates/piko-daemon/data"
updates_data := "crates/piko-updates/data"
gui_data := "crates/piko-gui/data"
applications := "/usr/share/applications"
icons := "/usr/share/icons/hicolor"

# Lists the recipes.
default:
    @just --list

# Builds everything in one cargo run, as the user who runs `just`.
build *args:
    cargo build --release {{args}} -p piko -p piko-daemon -p piko-gui -p piko-updates

# Copies the texts of `locales/*/system.ftl` into the polkit policy and the desktop file.
translations:
    PIKO_WRITE_TRANSLATIONS=1 cargo test -q -p piko --test translations the_system_files_hold_their_translations

# Builds and installs everything.
install: build copy

# Copies what `build` made.
copy: piko-copy daemon-copy updates-copy gui-copy

# Builds the `piko` command, as the user who runs `just`.
piko-build *args:
    cargo build --release {{args}} -p piko

# Installs the `piko` command, its manual pages and its shell completions.
piko-install: piko-build piko-copy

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

# `xargs` fails when one `install` fails, and `find -exec` does not.
# Copies the built `piko` command and its files. The recipes above build it first.
piko-copy: piko-assets
    {{sudo}} install -Dm755 target/release/piko "{{destdir}}/usr/bin/piko"
    cd target/share && find . -type f -print0 | xargs -0 -I{} {{sudo}} install -Dm644 {} "{{absolute_destdir}}/usr/share/{}"

# Removes what `piko-install` installed.
piko-uninstall:
    sudo rm -f /usr/bin/piko \
        /usr/share/bash-completion/completions/piko \
        /usr/share/fish/vendor_completions.d/piko.fish \
        /usr/share/zsh/site-functions/_piko \
        /usr/share/man/man8/piko.8* /usr/share/man/man8/piko-*.8*

# Removes what `install` installed.
uninstall: piko-uninstall updates-uninstall daemon-uninstall gui-uninstall

# Builds the graphical frontend, as the user who runs `just`.
gui-build *args:
    cargo build --release {{args}} -p piko-gui

# Installs the graphical frontend, its desktop file and its icons.
gui-install: gui-build gui-copy

# Copies the built frontend, its desktop file and its icons. `gui-install` builds it first.
gui-copy:
    {{sudo}} install -Dm755 target/release/piko-gui "{{destdir}}/usr/bin/piko-gui"
    {{sudo}} install -Dm644 {{gui_data}}/org.manjaro.Piko.desktop "{{destdir}}{{applications}}/org.manjaro.Piko.desktop"
    {{sudo}} install -Dm644 {{gui_data}}/org.manjaro.Piko.service "{{destdir}}/usr/share/dbus-1/services/org.manjaro.Piko.service"
    {{sudo}} install -Dm644 {{gui_data}}/icons/org.manjaro.Piko.svg "{{destdir}}{{icons}}/scalable/apps/org.manjaro.Piko.svg"
    {{sudo}} install -Dm644 {{gui_data}}/icons/org.manjaro.Piko-symbolic.svg "{{destdir}}{{icons}}/symbolic/apps/org.manjaro.Piko-symbolic.svg"
    {{sudo}} install -Dm644 {{gui_data}}/icons/org.manjaro.Piko-updates-symbolic.svg "{{destdir}}{{icons}}/symbolic/apps/org.manjaro.Piko-updates-symbolic.svg"
    @if [ -z "{{destdir}}" ]; then just gui-reload; fi

# A package gets this from the pacman hooks of `desktop-file-utils` and `gtk-update-icon-cache`.
# Makes the desktop read the desktop files and the icons again.
gui-reload:
    sudo update-desktop-database -q {{applications}}
    sudo gtk-update-icon-cache -qtf {{icons}}

# Removes what `gui-install` installed.
gui-uninstall:
    sudo rm -f /usr/bin/piko-gui \
        {{applications}}/org.manjaro.Piko.desktop \
        /usr/share/dbus-1/services/org.manjaro.Piko.service \
        {{icons}}/scalable/apps/org.manjaro.Piko.svg \
        {{icons}}/symbolic/apps/org.manjaro.Piko-symbolic.svg \
        {{icons}}/symbolic/apps/org.manjaro.Piko-updates-symbolic.svg
    just gui-reload

# Builds the check for updates, as the user who runs `just`.
updates-build *args:
    cargo build --release {{args}} -p piko-updates

# Installs the check for updates and its user units. `gui-install` installs its icon.
updates-install: updates-build updates-copy

# Copies the built check for updates and its files. The recipes above build it first.
updates-copy:
    {{sudo}} install -Dm755 target/release/piko-updates "{{destdir}}/usr/lib/piko/piko-updates"
    {{sudo}} install -Dm644 {{updates_data}}/org.manjaro.Piko.Updates1.service "{{destdir}}/usr/share/dbus-1/services/org.manjaro.Piko.Updates1.service"
    {{sudo}} install -Dm644 {{updates_data}}/piko-updates.service "{{destdir}}/usr/lib/systemd/user/piko-updates.service"
    {{sudo}} install -Dm644 {{updates_data}}/piko-updates-check.service "{{destdir}}/usr/lib/systemd/user/piko-updates-check.service"
    {{sudo}} install -Dm644 {{updates_data}}/piko-updates-check.timer "{{destdir}}/usr/lib/systemd/user/piko-updates-check.timer"
    @if [ -z "{{destdir}}" ]; then just updates-reload; fi

# The program of the last install runs while updates are available, so it is stopped. The timer of
# the check starts the new one.
# Makes systemd and the session bus of the user read their files again, and enables the timer.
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
daemon-install: daemon-build daemon-copy

# Copies the built service and its system files. The recipes above build it first.
daemon-copy:
    {{sudo}} install -Dm755 target/release/piko-daemon "{{destdir}}/usr/lib/piko/piko-daemon"
    {{sudo}} install -Dm644 {{daemon_data}}/org.manjaro.Piko1.conf "{{destdir}}/usr/share/dbus-1/system.d/org.manjaro.Piko1.conf"
    {{sudo}} install -Dm644 {{daemon_data}}/org.manjaro.Piko1.service "{{destdir}}/usr/share/dbus-1/system-services/org.manjaro.Piko1.service"
    {{sudo}} install -Dm644 {{daemon_data}}/piko-daemon.service "{{destdir}}/usr/lib/systemd/system/piko-daemon.service"
    {{sudo}} install -Dm644 {{daemon_data}}/org.manjaro.Piko1.policy "{{destdir}}/usr/share/polkit-1/actions/org.manjaro.Piko1.policy"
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

# The oldest Rust version and the tests that need a real ALPM system are not checked here.
# Runs the checks to pass before a commit.
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked
    cargo doc --workspace --no-deps --locked
    cargo deny check
