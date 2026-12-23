//! For tests: a service and a client joined by a socket pair, with no bus (so nothing on any
//! real bus is touched).

use std::os::unix::net::UnixStream;
use zbus::object_server::Interface;
use zbus::{Connection, Guid, connection};

/// `(server, client)`: `iface` is served at `path` on the server's side.
pub async fn pair<I: Interface>(path: &str, iface: I) -> (Connection, Connection) {
    let (a, b) = UnixStream::pair().expect("a socket pair");
    let server = connection::Builder::async_io_unix_stream(a)
        .server(Guid::generate())
        .expect("a server")
        .p2p()
        .serve_at(path, iface)
        .expect("the object is served");
    let client = connection::Builder::async_io_unix_stream(b).p2p();
    let both = futures_util::future::try_join(server.build(), client.build());
    both.await.expect("both ends connect")
}

/// Runs `f` on a main context of its own, as the calls with a time limit need.
pub fn block_on<F: std::future::Future>(f: F) -> F::Output {
    let ctx = adw::glib::MainContext::new();
    ctx.with_thread_default(|| ctx.block_on(f))
        .expect("the context is free")
}
