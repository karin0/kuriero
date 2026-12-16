mod config;
mod net;
mod render;
mod state;
mod telegram;
mod watch;

use std::cell::RefCell;
use std::env;
use std::ffi::OsString;
use std::panic::{UnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use futures_util::future::join_all;
use log::{error, info, warn};

use crate::render::Report;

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

/// The report `lay_out` gives, or the one of a failed mail where it panics. A process
/// that such a mail ended would meet the mail again each time it started, and send no
/// mail of any account.
fn guarded(account: &str, uid: u32, lay_out: impl FnOnce() -> Report + UnwindSafe) -> Report {
    catch_unwind(lay_out).unwrap_or_else(|_| {
        error!("{account}: laying out mail {uid} panicked, sending a notice in its place");
        Report::failed(account)
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    krr_logger::init!().expect("the only logger");
    let config = config::load();
    let state = RefCell::new(state::State::load());
    let connector = net::connector();
    let bot = telegram::bot(&config.api_base, &config.token);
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
                let report = guarded(&account.name, mail.uid, || {
                    render::render(&account.name, &mail.raw)
                });
                let started = Instant::now();
                telegram::send(config.chat, &report, async |message| {
                    telegram::post(&bot, message).await
                })
                .await;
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

    use super::{Report, absolute, guarded};

    #[test]
    fn a_mail_whose_layout_panics_is_reported_by_a_notice() {
        assert_eq!(
            guarded("gmx", 7, || panic!("a mail the layout fails on")),
            Report::failed("gmx")
        );
        assert_eq!(
            Report::failed("gmx").head,
            "<p><b>(unreadable mail)</b><br><b>To:</b> #gmx</p>"
        );
    }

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
