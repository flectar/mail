//! A closed port that stays closed. The core's own tests and the app's use it
//! too.

use std::net::{TcpListener, TcpStream};

/// A loopback port nothing listens on, for tests of refused connections.
/// Until the returned value is dropped it keeps a connection on the port, so
/// the system can't give the port to another test's server, nor choose it as
/// the source of the connection under test and connect that connection to
/// itself. A socket that is only bound isn't enough, as macOS doesn't answer
/// for it, and the connection under test would wait instead of being refused.
/// Go's TestDialClosedPortFailFast reserves its port the same way.
pub(crate) fn closed_loopback_port() -> (u16, (TcpStream, TcpStream)) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let client = TcpStream::connect(address).unwrap();
    let (server, _) = listener.accept().unwrap();
    (address.port(), (client, server))
}
