//! Async D-Bus client for `hidrad`. Every call returns a line for the user on failure.

use crate::messages::{BUS_GENERIC, REFUSED, plain};
use adw::glib;
use futures_util::{Stream, StreamExt, stream};
use hidra_config::lang::{Text, txt};
use hidra_config::{BUS_NAME, DeviceView, INTERFACE, LANGUAGE_CHANGED, OBJECT_PATH};
use std::future::Future;
use std::time::Duration;
use zbus::{Connection, Proxy, fdo};

/// The daemon answers after a file write; a call that takes longer is a hung daemon, and
/// zbus waits for ever.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(5);
pub const NO_ANSWER: Text = txt("The service does not answer");
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const BAD_REPLY: Text = txt("The service sent an invalid answer.");

#[derive(Clone)]
pub struct Client {
    conn: Connection,
    proxy: Proxy<'static>,
}

impl Client {
    /// Connects to the session bus; succeeds even if `hidrad` is not running.
    pub async fn connect() -> zbus::Result<Client> {
        let conn = Connection::session().await?;
        let proxy = Proxy::new(&conn, BUS_NAME, OBJECT_PATH, INTERFACE).await?;
        Ok(Client { conn, proxy })
    }

    /// A client over a connection that is not the session bus (a test's).
    #[cfg(test)]
    pub async fn over(conn: Connection) -> zbus::Result<Client> {
        let proxy = Proxy::new(&conn, BUS_NAME, OBJECT_PATH, INTERFACE).await?;
        Ok(Client { conn, proxy })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub async fn devices(&self) -> Result<Vec<DeviceView>, String> {
        let json: String = answered(self.proxy.call("ListDevices", &())).await?;
        parse_device_list(&json)
    }

    pub async fn device(&self, id: &str) -> Result<DeviceView, String> {
        let json: String = answered(self.proxy.call("GetDevice", &(id,))).await?;
        parse_device(&json)
    }

    /// Codes of what keeps the devices from working. A service older than the method has none
    /// to report.
    pub async fn problems(&self) -> Result<Vec<String>, String> {
        let call = async {
            match self.proxy.call("ListProblems", &()).await {
                Err(zbus::Error::MethodError(name, ..)) if name == UNKNOWN_METHOD => Ok(Vec::new()),
                codes => codes.map_err(|e| e.to_string()),
            }
        };
        answered_within(CALL_TIMEOUT, call).await
    }

    /// `overlay` is a partial settings object; the daemon merges it.
    pub async fn set(&self, id: &str, overlay: &serde_json::Value) -> Result<(), String> {
        let body = (id, overlay.to_string());
        answered(self.proxy.call("SetSettings", &body)).await
    }

    /// Adds the profile of application `app`, or renames it.
    pub async fn add_app(&self, id: &str, app: &str, name: &str) -> Result<(), String> {
        answered(self.proxy.call("AddApp", &(id, app, name))).await
    }

    pub async fn remove_app(&self, id: &str, app: &str) -> Result<(), String> {
        answered(self.proxy.call("RemoveApp", &(id, app))).await
    }

    /// As `set`, for the profile of `app`: the overlay goes over its effective settings.
    pub async fn set_app(
        &self,
        id: &str,
        app: &str,
        overlay: &serde_json::Value,
    ) -> Result<(), String> {
        let body = (id, app, overlay.to_string());
        answered(self.proxy.call("SetAppSettings", &body)).await
    }

    /// The profile of `app` stops differing from the default profile in `fields`.
    pub async fn reset_app(&self, id: &str, app: &str, fields: &[&str]) -> Result<(), String> {
        answered(self.proxy.call("ResetAppSettings", &(id, app, fields))).await
    }

    /// The application that was in front last, other than Hidra; `""` if there was none.
    /// An older service has no such method: the error is for the caller to ignore.
    pub async fn last_app(&self) -> Result<String, String> {
        answered(self.proxy.call("LastApp", &())).await
    }

    pub async fn set_gesture_threshold(&self, id: &str, v: u16) -> Result<(), String> {
        answered(self.proxy.call("SetGestureThreshold", &(id, v))).await
    }

    /// Puts the config back as it was before the last import.
    pub async fn undo_import(&self) -> Result<(), String> {
        answered(self.proxy.call("UndoImport", &())).await
    }

    /// The whole config as the text of a settings file.
    pub async fn export(&self) -> Result<String, String> {
        answered(self.proxy.call("ExportSettings", &())).await
    }

    /// Applies a settings file's text to the devices it names; with `replace` a device's
    /// settings become the file's, otherwise the file is laid over them.
    pub async fn import(&self, text: &str, replace: bool) -> Result<(), String> {
        answered(self.proxy.call("ImportSettings", &(text, replace))).await
    }

    /// Tells the top bar icon to read the saved language again.
    pub async fn language_changed(&self) -> zbus::Result<()> {
        let to = None::<&str>;
        self.conn
            .emit_signal(to, OBJECT_PATH, INTERFACE, LANGUAGE_CHANGED, &())
            .await
    }

    /// Subscribes to `DeviceChanged` and yields its ids. The stream ends if the bus
    /// connection is lost.
    pub async fn changes(&self) -> Result<impl Stream<Item = String> + use<>, String> {
        let signals = self
            .proxy
            .receive_signal("DeviceChanged")
            .await
            .map_err(describe)?;
        Ok(signals.filter_map(|msg| {
            let id = msg.body().deserialize::<String>();
            std::future::ready(log_err(id, "DeviceChanged body"))
        }))
    }

    /// Whether `hidrad` owns its bus name: the current state first, then every change.
    pub async fn service_presence(&self) -> Result<impl Stream<Item = bool> + use<>, String> {
        presence(self.conn.clone()).await.map_err(describe)
    }
}

async fn presence(conn: Connection) -> zbus::Result<impl Stream<Item = bool>> {
    let bus = fdo::DBusProxy::new(&conn).await?;
    // Subscribe before asking, so no change is missed in between.
    let changes = bus
        .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
        .await?;
    let now = bus.name_has_owner(BUS_NAME.try_into()?).await?;
    let changes = changes.filter_map(|s| {
        let up = s.args().map(|a| a.new_owner().is_some());
        std::future::ready(log_err(up, "NameOwnerChanged"))
    });
    Ok(stream::iter([now]).chain(changes))
}

/// A method call's result: a line for the user on failure, `NO_ANSWER` if it hangs.
async fn answered<T>(call: impl Future<Output = zbus::Result<T>>) -> Result<T, String> {
    answered_within(CALL_TIMEOUT, async { call.await.map_err(describe) }).await
}

/// `call`'s result, or `NO_ANSWER` if it is not there after `limit`.
pub async fn answered_within<T>(
    limit: Duration,
    call: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    glib::future_with_timeout(limit, call)
        .await
        .unwrap_or_else(|_| Err(NO_ANSWER.tr().to_string()))
}

fn log_err<T, E: std::fmt::Display>(r: Result<T, E>, what: &str) -> Option<T> {
    r.map_err(|e| eprintln!("hidra: {what}: {e}")).ok()
}

/// The error in plain words. When all it says is one generic line, the original goes to
/// stderr.
fn describe(e: zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, msg, _) => {
            let text = msg.as_deref().unwrap_or(name.as_str());
            let shown = plain(Some(name.as_str()), text);
            if shown == BUS_GENERIC.tr() || shown == REFUSED.tr() {
                eprintln!("hidra: bus error {name}: {text}");
            }
            shown
        }
        other => {
            eprintln!("hidra: bus: {other}");
            BUS_GENERIC.tr().to_string()
        }
    }
}

pub fn parse_device_list(json: &str) -> Result<Vec<DeviceView>, String> {
    serde_json::from_str(json).map_err(bad_reply)
}

pub fn parse_device(json: &str) -> Result<DeviceView, String> {
    serde_json::from_str(json).map_err(bad_reply)
}

fn bad_reply(e: serde_json::Error) -> String {
    eprintln!("hidra: bad reply: {e}");
    BAD_REPLY.tr().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `GetDevice` output for an MX Master 3S with example settings.
    const DEVICE: &str = include_str!("../tests/fixtures/device.json");

    #[test]
    fn parses_a_device() {
        let d = parse_device(DEVICE).unwrap();
        assert_eq!(d.id, "TEST0001");
        assert_eq!(d.name, "MX Master 3S");
        assert_eq!(d.battery.unwrap().percent, 80);
        assert_eq!(d.caps.unwrap().controls.len(), 8);
        assert_eq!(d.gesture_threshold, 50);
    }

    #[test]
    fn parses_a_list() {
        let list = parse_device_list(&format!("[{DEVICE},{DEVICE}]")).unwrap();
        assert_eq!(list.len(), 2);
        assert!(parse_device_list("[]").unwrap().is_empty());
    }

    #[test]
    fn offline_device_without_caps_parses() {
        let mut v: serde_json::Value = serde_json::from_str(DEVICE).unwrap();
        v["online"] = false.into();
        v["caps"] = serde_json::Value::Null;
        v["battery"] = serde_json::Value::Null;
        let d = parse_device(&v.to_string()).unwrap();
        assert!(!d.online && d.caps.is_none() && d.battery.is_none());
    }

    #[test]
    fn an_unanswered_call_ends_with_a_message() {
        glib::MainContext::new()
            .with_thread_default(|| {
                let hang = answered_within(
                    Duration::from_millis(30),
                    std::future::pending::<Result<(), String>>(),
                );
                let ok = answered_within(Duration::from_millis(30), async { Ok(7) });
                let ctx = glib::MainContext::ref_thread_default();
                assert_eq!(ctx.block_on(hang), Err(NO_ANSWER.tr().to_string()));
                assert_eq!(ctx.block_on(ok), Ok(7));
            })
            .expect("context is free");
    }

    #[test]
    fn bad_json_is_an_error_not_a_panic() {
        assert_eq!(parse_device("{"), Err(BAD_REPLY.tr().to_string()));
        assert_eq!(parse_device_list("{}"), Err(BAD_REPLY.tr().to_string()));
    }

    /// Manual smoke test against the real daemon: `cargo test -p hidra-gui -- --ignored`.
    #[test]
    #[ignore = "needs a running hidrad on the session bus"]
    fn live_daemon() {
        let ex = zbus::block_on(async {
            let c = Client::connect().await.unwrap();
            let up = std::pin::pin!(c.service_presence().await.unwrap())
                .next()
                .await;
            let devices = c.devices().await.unwrap();
            let err = c.device("nope").await.unwrap_err();
            (up, devices.len(), err)
        });
        assert_eq!(ex.0, Some(true));
        eprintln!("{} devices, GetDevice(nope): {}", ex.1, ex.2);
    }
}
