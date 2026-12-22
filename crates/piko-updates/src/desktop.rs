//! What the program asks of the desktop: the graphical frontend, and the kind of connection.

use std::collections::HashMap;

use piko_dbus::updates::{FRONTEND, SHOW_UPDATES};
use zbus::Variant;

/// The path of the application object, which GLib derives from the application ID.
const FRONTEND_PATH: &str = "/org/manjaro/Piko";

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
/// cannot be asked, or does not answer within `timeout`: a system without NetworkManager still
/// checks, and a check is never stuck behind it.
pub(crate) fn is_metered(timeout: std::time::Duration) -> bool {
    /// `NM_METERED_YES`.
    const YES: u32 = 1;
    /// `NM_METERED_GUESS_YES`.
    const GUESS_YES: u32 = 3;
    let metered: zbus::Result<u32> = zbus::block_on(async {
        let bus = zbus::connection::Builder::system().method_timeout(timeout).build().await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_of_the_frontend_is_its_application_id() {
        assert_eq!(FRONTEND_PATH, format!("/{}", FRONTEND.replace('.', "/")));
    }
}
