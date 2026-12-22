//! Read-only view of `hidrad` on the session bus: its presence, `DeviceChanged` and
//! `ListDevices`; and the app's word that the language changed. This program never sends a
//! setting.

use futures_util::{Stream, StreamExt, stream};
use hidra_config::{BUS_NAME, DeviceView, INTERFACE, LANGUAGE_CHANGED, OBJECT_PATH};
use zbus::{Connection, MatchRule, MessageStream, Proxy, fdo, message};

/// Something that may have changed what the top bar shows.
pub enum Event {
    /// `hidrad` appeared on or left the bus.
    Presence(bool),
    /// A device's state changed.
    Changed,
    /// The app saved another language.
    Language,
}

pub struct Daemon {
    proxy: Proxy<'static>,
}

impl Daemon {
    pub async fn connect(conn: &Connection) -> zbus::Result<Daemon> {
        let proxy = Proxy::new(conn, BUS_NAME, OBJECT_PATH, INTERFACE).await?;
        Ok(Daemon { proxy })
    }

    /// The current presence first, then every change of it, every `DeviceChanged` and every
    /// `LanguageChanged`. All subscriptions exist before the first item, so nothing is missed
    /// in between.
    pub async fn events(&self, conn: &Connection) -> zbus::Result<impl Stream<Item = Event>> {
        let changes = self.proxy.receive_signal("DeviceChanged").await?;
        let language = language_changes(conn).await?;
        let presence = presence(conn).await?;
        let changes = changes.map(|_| Event::Changed);
        let own = stream::select(changes, language.map(|_| Event::Language));
        Ok(stream::select(presence.map(Event::Presence), own))
    }

    pub async fn devices(&self) -> Result<Vec<DeviceView>, String> {
        let json: String = self
            .proxy
            .call("ListDevices", &())
            .await
            .map_err(|e| e.to_string())?;
        parse_devices(&json)
    }
}

async fn presence(conn: &Connection) -> zbus::Result<impl Stream<Item = bool> + use<>> {
    let bus = fdo::DBusProxy::new(conn).await?;
    let changes = bus
        .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
        .await?;
    let now = bus.name_has_owner(BUS_NAME.try_into()?).await?;
    let changes = changes.filter_map(|s| {
        let up = s.args().map(|a| a.new_owner().is_some());
        std::future::ready(
            up.map_err(|e| eprintln!("hidra-tray: NameOwnerChanged: {e}"))
                .ok(),
        )
    });
    Ok(stream::iter([now]).chain(changes))
}

/// From any sender: the signal carries nothing to trust, it only says to read the file.
async fn language_changes(conn: &Connection) -> zbus::Result<MessageStream> {
    let rule = MatchRule::builder()
        .msg_type(message::Type::Signal)
        .path(OBJECT_PATH)?
        .interface(INTERFACE)?
        .member(LANGUAGE_CHANGED)?
        .build();
    MessageStream::for_match_rule(rule, conn, None).await
}

fn parse_devices(json: &str) -> Result<Vec<DeviceView>, String> {
    serde_json::from_str(json).map_err(|e| format!("invalid device list: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_json_is_an_error_not_a_panic() {
        assert!(parse_devices("{").is_err());
        assert!(parse_devices("{}").is_err());
        assert!(parse_devices("[]").unwrap().is_empty());
    }
}
