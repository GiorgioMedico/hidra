//! `hidra-tray`: the Hidra logo in the top bar, with the battery of the connected devices.
//! No GTK, no polling: it sleeps until the daemon or the bus says something changed.

mod daemon;
mod model;
mod sync;
mod tray;

use daemon::{Daemon, Event};
use futures_util::future::{Either, select};
use futures_util::{Stream, StreamExt};
use hidra_config::lang::{load_choice, set_current};
use ksni::TrayMethods;
use std::pin::pin;
use std::process::ExitCode;
use std::time::Duration;
use sync::Tracker;
use zbus::{Connection, connection::Builder};
use zruntime::{Shared, SharedRuntime, Sleep};

/// Taking this name makes the tray single-instance.
const BUS_NAME: &str = "io.github.giorgiomedico.Hidra.Tray";
/// `hidrad` answers after reading memory; a call that takes longer is a hung daemon.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("hidra-tray {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match zbus::block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hidra-tray: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let timers = SharedRuntime::current().map_err(|e| e.to_string())?;
    let Some(conn) = connect().await? else {
        eprintln!("hidra-tray: already running");
        return Ok(());
    };
    let daemon = Daemon::connect(&conn).await.map_err(|e| e.to_string())?;
    let mut events = pin!(daemon.events(&conn).await.map_err(|e| e.to_string())?);
    // After subscribing: a language chosen meanwhile is in the file or comes as an event.
    set_current(load_choice());
    // `assume_sni_available`: no StatusNotifierWatcher yet (extension off, shell still
    // starting) is not an error; the item registers when one appears.
    let handle = tray::HidraTray::default()
        .assume_sni_available(true)
        .spawn()
        .await
        .map_err(|e| e.to_string())?;
    let mut sync = Tracker::default();
    let mut shown = sync.shown().clone();
    // At most one pending timer, and only while a read is being retried.
    let mut retry: Option<Sleep<Shared>> = None;
    while let Some(wake) = next_wake(&mut events, &mut retry).await {
        let mut relabel = false;
        match wake {
            Wake::Event(Event::Language) => {
                set_current(load_choice());
                relabel = true;
            }
            Wake::Event(Event::Presence(false)) => {
                retry = None;
                sync.daemon_absent();
            }
            Wake::Event(_) => {
                sync.daemon_active();
                retry = ask(&daemon, &mut sync, &timers).await;
            }
            Wake::Retry => retry = ask(&daemon, &mut sync, &timers).await,
        }
        if relabel || sync.shown() != &shown {
            shown = sync.shown().clone();
            if handle.update(|t| t.state = shown.clone()).await.is_none() {
                return Err("the tray service stopped".into());
            }
        }
    }
    Err("the bus connection was lost".into())
}

enum Wake {
    Event(Event),
    Retry,
}

/// The next event, or that the retry is due. `None`: the bus connection is gone.
async fn next_wake(
    events: &mut (impl Stream<Item = Event> + Unpin),
    retry: &mut Option<Sleep<Shared>>,
) -> Option<Wake> {
    let timer = async {
        match retry {
            Some(t) => t.await,
            None => std::future::pending().await,
        }
    };
    match select(events.next(), pin!(timer)).await {
        Either::Left((event, _)) => event.map(Wake::Event),
        Either::Right(_) => Some(Wake::Retry),
    }
}

/// Reads the device list into `sync`; the timer for the next try if the read failed.
async fn ask(daemon: &Daemon, sync: &mut Tracker, timers: &SharedRuntime) -> Option<Sleep<Shared>> {
    let list = daemon.devices().await;
    if let Err(e) = &list {
        eprintln!("hidra-tray: ListDevices: {e}");
    }
    sync.answer(list).map(|wait| timers.sleep(wait))
}

/// The session connection owning `BUS_NAME`, or `None` if another tray already has it.
async fn connect() -> Result<Option<Connection>, String> {
    // zbus defaults let a second instance take the name over; keep only DoNotQueue.
    let built = Builder::session()
        .method_timeout(CALL_TIMEOUT)
        .allow_name_replacements(false)
        .replace_existing_names(false)
        .name(BUS_NAME)
        .build()
        .await;
    match built {
        Ok(conn) => Ok(Some(conn)),
        Err(zbus::Error::NameTaken) => Ok(None),
        Err(e) => Err(format!("cannot reach the session bus: {e}")),
    }
}
