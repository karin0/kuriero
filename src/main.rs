mod config;
mod net;
mod watch;

use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::future::join_all;
use log::{info, warn};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    krr_logger::init!().expect("the only logger");
    let config = config::load();
    let connector = net::connector();
    join_all(config.accounts.iter().map(|account| {
        watch::watch(
            account,
            || net::connect(&connector, &account.host),
            async |mail: &watch::Mail| {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("a clock after 1970");
                match mail.received {
                    Some(received) => info!(
                        "{}: mail {} seen {} s after it arrived",
                        account.name,
                        mail.uid,
                        now.as_secs().cast_signed() - received.cast_signed()
                    ),
                    None => warn!(
                        "{}: mail {} seen, and the server gave no time of its arrival",
                        account.name, mail.uid
                    ),
                }
            },
        )
    }))
    .await;
}
