mod config;
mod net;
mod render;
mod state;
mod telegram;
mod watch;

use std::cell::RefCell;
use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use frankenstein::AsyncTelegramApi;
use futures_util::future::join_all;
use log::{error, info, warn};
use tokio::sync::Mutex;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// The XDG base directory of `variable`, or `default` under the home directory.
fn xdg_home(variable: &str, default: &str) -> PathBuf {
    absolute(env::var_os(variable))
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").expect("HOME")).join(default))
}

/// The directory an XDG variable gives, which is one only when its path is absolute.
fn absolute(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    krr_logger::init!().expect("the only logger");
    let config = config::load();
    let state = RefCell::new(state::State::load());
    let connector = net::connector();
    let bot = telegram::bot(&config.api_base, &config.token);
    // The texts of one mail are sent before those of the next, so that two mails that
    // arrive together stay apart in the chat.
    let chat = Mutex::new(());
    join_all(config.accounts.iter().map(|account| {
        let cursor = state.borrow().cursor(account);
        watch::watch(
            account,
            cursor,
            || net::connect(&connector, &account.host),
            |cursor| {
                if let Err(error) = state.borrow_mut().record(account, cursor) {
                    error!("{}: the cursor is not saved: {error}", account.name);
                }
            },
            async |mail: &watch::Mail| {
                let seen = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("a clock after 1970");
                let texts = render::render(&account.name, &mail.raw);
                let started = Instant::now();
                {
                    let _turn = chat.lock().await;
                    telegram::send(config.chat, &texts, async |params| {
                        bot.send_message(params).await.map(drop)
                    })
                    .await;
                }
                let sent = started.elapsed().as_millis();
                match mail.received {
                    Some(received) => info!(
                        "{}: mail {} seen {} s after it arrived and sent in {sent} ms",
                        account.name,
                        mail.uid,
                        seen.as_secs().cast_signed() - received.cast_signed()
                    ),
                    None => warn!(
                        "{}: mail {} sent in {sent} ms, and the server gave no time of its arrival",
                        account.name, mail.uid
                    ),
                }
            },
        )
    }))
    .await;
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::absolute;

    #[test]
    fn an_xdg_variable_gives_a_directory_only_by_an_absolute_path() {
        assert_eq!(
            absolute(Some("/var/state".into())),
            Some(PathBuf::from("/var/state"))
        );
        assert_eq!(absolute(Some("state".into())), None);
        assert_eq!(absolute(Some("".into())), None);
        assert_eq!(absolute(None), None);
    }
}
