//! Helpers shared by the integration tests.

use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};

use anyhow::{Context, Result};

/// Ports handed out to test servers. The range sits below the ephemeral ports
/// of Linux (32768+) and macOS/Windows (49152+), so the kernel never gives one
/// of these to an outgoing connection or to somebody else's `bind(":0")`.
const PORTS: std::ops::Range<u16> = 20_000..32_000;

/// Pick a loopback address for a server this test is about to start.
///
/// The TCP port has to be free when the server starts, so it cannot stay bound
/// here. Merely finding a free port would let two parallel tests pick the same
/// one, and then talk to each other's server. The UDP port of the same number
/// is bound as a claim instead, and held until this test process exits.
pub fn reserve_local_addr() -> Result<SocketAddr> {
    // Processes start at different places only to skip fewer claimed ports.
    let start = std::process::id() as usize * 40 % PORTS.len();
    PORTS
        .cycle()
        .skip(start)
        .take(PORTS.len())
        .map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .find(|addr| match UdpSocket::bind(addr) {
            Ok(claim) => {
                std::mem::forget(claim);
                TcpListener::bind(addr).is_ok()
            }
            Err(_) => false,
        })
        .context("no free port for a test server")
}
