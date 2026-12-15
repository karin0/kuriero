//! The TLS connection to an IMAP server.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use log::warn;
use rustls_platform_verifier::ConfigVerifierExt;
use socket2::{SockRef, TcpKeepalive};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;

use crate::Result;

const IMAPS: u16 = 993;
/// The wait for each step of a connection: the addresses of the host, the answer of
/// each address, and the TLS handshake.
const STEP_TIMEOUT: Duration = Duration::from_secs(10);

pub fn connector() -> TlsConnector {
    let config = ClientConfig::with_platform_verifier().expect("the system's certificates");
    TlsConnector::from(Arc::new(config))
}

pub async fn connect(connector: &TlsConnector, host: &str) -> Result<TlsStream<TcpStream>> {
    let name = ServerName::try_from(host.to_owned())?;
    let addresses = timeout(STEP_TIMEOUT, lookup_host((host, IMAPS))).await??;
    let tcp = reached(addresses, TcpStream::connect).await?;
    // async-imap writes a command in several pieces. Under Nagle's algorithm every
    // piece after the first waits for the server to acknowledge the first, which
    // adds a round trip to each command.
    tcp.set_nodelay(true)?;
    // An idle connection carries no traffic for minutes, so only the probes reveal
    // that the path to the server is gone, about two minutes after it went.
    let probes = TcpKeepalive::new()
        .with_time(Duration::from_mins(1))
        .with_interval(Duration::from_secs(15))
        .with_retries(4);
    SockRef::from(&tcp).set_tcp_keepalive(&probes)?;
    Ok(timeout(STEP_TIMEOUT, connector.connect(name, tcp)).await??)
}

/// The connection to the first of `addresses` that answers `connect`. Each address has
/// its own wait, since the system waits about two minutes for one that drops the
/// packets, such as an IPv6 address on a network that routes only IPv4.
async fn reached<T>(
    addresses: impl Iterator<Item = SocketAddr>,
    mut connect: impl AsyncFnMut(SocketAddr) -> io::Result<T>,
) -> Result<T> {
    let mut failure: Option<String> = None;
    for address in addresses {
        if let Some(failure) = &failure {
            warn!("{failure}, trying {address}");
        }
        failure = Some(match timeout(STEP_TIMEOUT, connect(address)).await {
            Ok(Ok(connection)) => return Ok(connection),
            Ok(Err(error)) => format!("{address}: {error}"),
            Err(elapsed) => format!("{address}: {elapsed}"),
        });
    }
    Err(failure
        .unwrap_or_else(|| "the host has no address".to_owned())
        .into())
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::io::{Error, ErrorKind};
    use std::net::SocketAddr;

    use tokio::time::Instant;

    use super::{STEP_TIMEOUT, reached};

    fn address(text: &str) -> SocketAddr {
        text.parse().expect("an address")
    }

    #[tokio::test(start_paused = true)]
    async fn an_address_that_does_not_answer_gives_way_to_the_next_after_its_wait() {
        let silent = address("[2001:db8::1]:993");
        let refusing = address("192.0.2.1:993");
        let answering = address("192.0.2.2:993");
        let started = Instant::now();
        let reached = reached([silent, refusing, answering].into_iter(), async |address| {
            if address == silent {
                pending().await
            } else if address == refusing {
                Err(Error::from(ErrorKind::ConnectionRefused))
            } else {
                Ok(address)
            }
        })
        .await
        .expect("a connection");
        assert_eq!(reached, answering);
        assert_eq!(started.elapsed(), STEP_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_no_address_of_which_answers_fails_with_the_last_failure() {
        let refused = async |_| Err::<(), _>(Error::from(ErrorKind::ConnectionRefused));
        let error = reached([address("192.0.2.1:993")].into_iter(), refused)
            .await
            .expect_err("no connection");
        assert_eq!(error.to_string(), "192.0.2.1:993: connection refused");
        let error = reached(std::iter::empty(), refused)
            .await
            .expect_err("no connection");
        assert_eq!(error.to_string(), "the host has no address");
    }
}
