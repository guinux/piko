//! What the program asks of the desktop: the graphical frontend, and the kind of connection.

use std::collections::HashMap;

use zbus::Variant;

/// The application ID of `piko-gui`, the name it owns on the session bus.
pub(crate) const FRONTEND: &str = "org.manjaro.Piko";
/// The path of the application object, which GLib derives from the application ID.
const FRONTEND_PATH: &str = "/org/manjaro/Piko";
/// The action of the frontend that shows the available updates.
pub(crate) const SHOW_UPDATES: &str = "show-updates";

/// Shows the updates in the graphical frontend, which D-Bus activation starts when it does not
/// run. `token` is the activation token of the click.
///
/// # Errors
///
/// When the frontend is not installed, or does not start.
pub(crate) fn show_updates(
    connection: &zbus::Connection,
    token: Option<String>,
) -> zbus::Result<()> {
    let platform: HashMap<&str, Variant<'_>> =
        token.map(|token| ("activation-token", Variant::from(token))).into_iter().collect();
    let parameters: Vec<Variant<'_>> = Vec::new();
    zbus::block_on(connection.call_method(
        Some(FRONTEND),
        FRONTEND_PATH,
        Some("org.freedesktop.Application"),
        "ActivateAction",
        &(SHOW_UPDATES, parameters, platform),
    ))?;
    Ok(())
}

/// Whether NetworkManager says that the connection is metered, or guesses it. `false` when it
/// cannot be asked: a system without NetworkManager still checks.
pub(crate) fn is_metered() -> bool {
    /// `NM_METERED_YES`.
    const YES: u32 = 1;
    /// `NM_METERED_GUESS_YES`.
    const GUESS_YES: u32 = 3;
    let metered: zbus::Result<u32> = zbus::block_on(async {
        let bus = zbus::connection::Builder::system().build().await?;
        let manager = zbus::Proxy::new(
            &bus,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        )
        .await?;
        manager.get_property("Metered").await
    });
    matches!(metered, Ok(YES | GUESS_YES))
}
