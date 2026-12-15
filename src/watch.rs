//! Follows the inbox of one account and hands on each message that arrives.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::error::Error;
use std::fmt::Debug;
use std::time::Duration;

use async_imap::extensions::idle::Handle;
use async_imap::imap_proto::{AttributeValue, Response, Status};
use async_imap::{Client, Session};
use chrono::DateTime;
use futures_util::StreamExt;
use log::{debug, info, warn};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, sleep, timeout, timeout_at};

use crate::Result;
use crate::config::Account;

const COMMAND_TIMEOUT: Duration = Duration::from_mins(1);
/// The wait for the body of a message, which the server sends as one answer of up to
/// `MAIL_LIMIT`. A link of 3.5 KiB/s carries that much in five minutes.
const BODY_TIMEOUT: Duration = Duration::from_mins(5);
/// RFC 2177 has a client end each IDLE within 29 minutes, before the server takes it for
/// inactive.
const IDLE_LIMIT: Duration = Duration::from_mins(29);
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_mins(10);
/// A session that watched the inbox this long did not fail on what the retries wait
/// out, so the wait starts over.
const SETTLED: Duration = Duration::from_mins(1);
/// How much of a message is read. The text of a message precedes its attachments, so the
/// limit bounds the time and the memory a message with large attachments takes.
const MAIL_LIMIT: u32 = 1 << 20;
/// RFC 3501 writes an INTERNALDATE as `17-Jul-1996 02:44:25 -0700`.
const INTERNALDATE: &str = "%d-%b-%Y %H:%M:%S %z";

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Debug + Send {}

impl<S: AsyncRead + AsyncWrite + Unpin + Debug + Send> Stream for S {}

/// A message in the inbox.
pub struct Mail {
    pub uid: u32,
    /// When the server received it, in seconds since 1970, where the server said so.
    pub received: Option<u64>,
    /// The message as the server stores it, up to the first mebibyte.
    pub raw: Vec<u8>,
}

/// The newest message handed on. A UID identifies a message only under the UIDVALIDITY
/// the server announced with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub validity: u32,
    pub uid: u32,
}

async fn within<T, E>(command: impl Future<Output = std::result::Result<T, E>>) -> Result<T>
where
    E: Into<Box<dyn Error + Send + Sync>>,
{
    timeout(COMMAND_TIMEOUT, command).await?.map_err(Into::into)
}

/// Hands each message that arrives in the inbox after `cursor` to `deliver`, in the order
/// of arrival, including those that arrive while the connection is down. Without a
/// cursor it starts after the newest message of the inbox. It calls `record` with each
/// cursor it moves to, which is the cursor to give the next `watch`.
pub async fn watch<S: Stream>(
    account: &Account,
    mut cursor: Option<Cursor>,
    mut connect: impl AsyncFnMut() -> Result<S>,
    mut record: impl FnMut(Cursor),
    mut deliver: impl AsyncFnMut(&Mail),
) -> Infallible {
    let mut retry = RETRY_MIN;
    loop {
        let started = Instant::now();
        let mut watching = None;
        let Err(error) = follow(
            account,
            &mut connect,
            &mut cursor,
            &mut record,
            &mut deliver,
            &mut watching,
        )
        .await;
        if watching.is_some_and(|since: Instant| since.elapsed() >= SETTLED) {
            retry = RETRY_MIN;
        }
        warn!(
            "{}: {error} after {} s, reconnecting in {} s",
            account.name,
            started.elapsed().as_secs(),
            retry.as_secs()
        );
        sleep(retry).await;
        retry = (retry * 2).min(RETRY_MAX);
    }
}

/// Follows the inbox over one connection, until the connection fails. `watching` is set
/// once the session has read the inbox and starts to wait for mail.
async fn follow<S: Stream>(
    account: &Account,
    connect: &mut impl AsyncFnMut() -> Result<S>,
    cursor: &mut Option<Cursor>,
    record: &mut impl FnMut(Cursor),
    deliver: &mut impl AsyncFnMut(&Mail),
    watching: &mut Option<Instant>,
) -> Result<Infallible> {
    let mut client = Client::new(connect().await?);
    within(client.read_response())
        .await?
        .ok_or("the server closed the connection before greeting")?;
    let login = client.login(&account.user, &account.password);
    let mut session = within(async { login.await.map_err(|(error, _)| error) }).await?;

    // async-imap sets aside the untagged responses that arrive while one of its commands
    // runs. The server does not repeat an announcement, so the inbox is read again after
    // each.
    let announcements = session.unsolicited_responses.clone();
    let announced = || {
        let mut any = false;
        while announcements.try_recv().is_ok() {
            any = true;
        }
        any
    };

    // EXAMINE opens the inbox read-only, so the watcher cannot mark a message as read.
    let inbox = within(session.examine("INBOX")).await?;
    let validity = inbox.uid_validity.ok_or("the server gave no UIDVALIDITY")?;
    let next = inbox.uid_next.ok_or("the server gave no UIDNEXT")?;
    let cursor = match cursor {
        Some(cursor) if cursor.validity == validity => cursor,
        stale => {
            if stale.is_some() {
                warn!(
                    "{}: the server renumbered the inbox, so mail that arrived meanwhile is skipped",
                    account.name
                );
            }
            let start = Cursor {
                validity,
                uid: next.saturating_sub(1),
            };
            record(start);
            stale.insert(start)
        }
    };
    info!("{}: watching for mail after {}", account.name, cursor.uid);

    loop {
        let during_fetch = fetch(&mut session, cursor, record, deliver).await?;
        watching.get_or_insert_with(Instant::now);
        if announced() || during_fetch {
            continue;
        }
        let mut idle = session.idle();
        within(idle.init()).await?;
        if !announced() {
            wait(&account.name, &mut idle).await?;
        }
        session = within(idle.done()).await?;
    }
}

/// Hands on the messages above the cursor and moves the cursor past each. Returns
/// whether the server announced a change of the inbox meanwhile.
async fn fetch<S: Stream>(
    session: &mut Session<S>,
    cursor: &mut Cursor,
    record: &mut impl FnMut(Cursor),
    deliver: &mut impl AsyncFnMut(&Mail),
) -> Result<bool> {
    // `*` is the newest message, so the range reaches down to it when every message is
    // at or below the cursor, and the server answers with it. The server may also report
    // a change of flags among the answers, for any message and with or without its UID.
    let list = format!(
        "UID FETCH {}:* (UID INTERNALDATE)",
        u64::from(cursor.uid) + 1
    );
    let mut arrivals: BTreeMap<u32, Option<u64>> = BTreeMap::new();
    let mut announced = answers(session, &list, COMMAND_TIMEOUT, |attributes| {
        if let Some(uid) = uid(attributes).filter(|uid| *uid > cursor.uid) {
            let received = arrivals.entry(uid).or_default();
            *received = received.or_else(|| internal_date(attributes));
        }
    })
    .await?;

    for (uid, received) in arrivals {
        let read = format!("UID FETCH {uid} (UID BODY.PEEK[]<0.{MAIL_LIMIT}>)");
        let mut raw = None;
        announced |= answers(session, &read, BODY_TIMEOUT, |attributes| {
            raw = raw.take().or_else(|| body(attributes).map(<[u8]>::to_vec));
        })
        .await?;
        // A message deleted since it was listed has no body left to hand on.
        if let Some(raw) = raw {
            deliver(&Mail { uid, received, raw }).await;
        }
        cursor.uid = uid;
        record(*cursor);
    }
    Ok(announced)
}

/// Sends a FETCH and calls `read` with the attributes of each answer. Returns whether
/// the server announced a change of the inbox among the answers. `Session::uid_fetch`
/// would end at the completion of the command without reading its status, and a command
/// the server refused would look like one without an answer.
async fn answers<S: Stream>(
    session: &mut Session<S>,
    command: &str,
    answer_timeout: Duration,
    mut read: impl FnMut(&[AttributeValue]),
) -> Result<bool> {
    let tag = within(session.run_command(command)).await?;
    let mut announced = false;
    loop {
        let response = timeout(answer_timeout, session.read_response())
            .await??
            .ok_or("the server closed the connection")?;
        match response.parsed() {
            Response::Fetch(_, attributes) => read(attributes),
            Response::Done {
                tag: completed,
                status,
                outcome,
            } if *completed == tag => {
                return match status {
                    Status::Ok => Ok(announced),
                    _ => Err(format!(
                        "the server refused `{command}`: {}",
                        outcome.information.as_deref().unwrap_or_default()
                    )
                    .into()),
                };
            }
            _ => announced = true,
        }
    }
}

fn uid(attributes: &[AttributeValue]) -> Option<u32> {
    attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::Uid(uid) => Some(*uid),
        _ => None,
    })
}

/// The INTERNALDATE among the attributes, in seconds since 1970.
fn internal_date(attributes: &[AttributeValue]) -> Option<u64> {
    attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::InternalDate(date) => DateTime::parse_from_str(date, INTERNALDATE)
            .ok()
            .and_then(|date| u64::try_from(date.timestamp()).ok()),
        _ => None,
    })
}

fn body<'a>(attributes: &'a [AttributeValue]) -> Option<&'a [u8]> {
    attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::BodySection { data, .. } => data.as_deref(),
        _ => None,
    })
}

/// Waits in an IDLE until the server reports a change of the inbox or the IDLE is due
/// to end.
async fn wait<S: Stream>(account: &str, idle: &mut Handle<S>) -> Result<()> {
    let due = Instant::now() + IDLE_LIMIT;
    loop {
        let Ok(response) = timeout_at(due, idle.next()).await else {
            return Ok(());
        };
        let response = response.ok_or("the server closed the connection")??;
        match response.parsed() {
            Response::Data {
                status: Status::Ok, ..
            } => debug!("{account}: the server keeps the IDLE alive"),
            Response::Data {
                status: Status::Bye,
                outcome,
            } => {
                return Err(format!(
                    "the server ended the session: {}",
                    outcome.information.as_deref().unwrap_or_default()
                )
                .into());
            }
            // The completion of the IDLE, which the server sends unasked to end it.
            Response::Done { outcome, .. } => {
                return Err(format!(
                    "the server ended the IDLE: {}",
                    outcome.information.as_deref().unwrap_or_default()
                )
                .into());
            }
            announcement => {
                debug!("{account}: the server announced {announcement:?}");
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::future::pending;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
    use tokio::time::{Duration, Instant, sleep};

    use super::{
        BODY_TIMEOUT, COMMAND_TIMEOUT, Cursor, IDLE_LIMIT, MAIL_LIMIT, Mail, RETRY_MIN, SETTLED,
        watch,
    };
    use crate::Result;
    use crate::config::Account;

    const FETCH: &str = "(UID INTERNALDATE)";

    /// The command that reads the message `uid`.
    fn body_of(uid: u32) -> String {
        format!("UID FETCH {uid} (UID BODY.PEEK[]<0.{MAIL_LIMIT}>)")
    }

    /// The server's end of a connection, which plays the script of a test.
    struct Server(BufReader<DuplexStream>);

    impl Server {
        /// The client's end of a new connection, and the server's.
        fn pair() -> (DuplexStream, Server) {
            let (client, server) = duplex(4096);
            (client, Server(BufReader::new(server)))
        }

        async fn line(&mut self) -> String {
            let mut line = String::new();
            self.0.read_line(&mut line).await.expect("a line");
            line.strip_suffix("\r\n")
                .expect("a complete line")
                .to_owned()
        }

        async fn send(&mut self, line: &str) {
            let line = format!("{line}\r\n");
            self.0
                .get_mut()
                .write_all(line.as_bytes())
                .await
                .expect("a client that reads");
        }

        /// Reads the next command, which has to be `command`, and returns its tag.
        async fn expect(&mut self, command: &str) -> String {
            let line = self.line().await;
            let (tag, sent) = line.split_once(' ').expect("a tagged command");
            assert_eq!(sent, command);
            tag.to_owned()
        }

        /// Answers `command` with the untagged responses and its completion.
        async fn answer(&mut self, command: &str, untagged: &[&str]) {
            let tag = self.expect(command).await;
            for line in untagged {
                self.send(line).await;
            }
            self.send(&format!("{tag} OK done")).await;
        }

        /// Greets the client, logs it in and opens an inbox of three messages.
        async fn open(&mut self, validity: u32, next: u32) {
            self.send("* OK ready").await;
            self.answer("LOGIN \"someone\" \"secret\"", &[]).await;
            self.answer(
                "EXAMINE \"INBOX\"",
                &[
                    "* FLAGS (\\Seen)",
                    "* 3 EXISTS",
                    "* 0 RECENT",
                    &format!("* OK [UIDVALIDITY {validity}] valid"),
                    &format!("* OK [UIDNEXT {next}] predicted"),
                ],
            )
            .await;
        }

        /// Answers a fetch of the messages from `uid` with those of `messages`, each
        /// given as its sequence number and its UID.
        async fn fetch(&mut self, uid: u32, messages: &[(u32, u32)]) {
            let lines: Vec<String> = messages.iter().map(|message| fetched(*message)).collect();
            let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
            self.answer(&format!("UID FETCH {uid}:* {FETCH}"), &lines)
                .await;
        }

        /// Answers the fetch of the message `uid` with what `stored` returns for it.
        async fn mail(&mut self, sequence: u32, uid: u32) {
            self.mail_after(Duration::ZERO, sequence, uid).await;
        }

        /// Answers the fetch of the message `uid` once `wait` has passed.
        async fn mail_after(&mut self, wait: Duration, sequence: u32, uid: u32) {
            let raw = stored(uid);
            let tag = self.expect(&body_of(uid)).await;
            sleep(wait).await;
            self.send(&format!(
                "* {sequence} FETCH (UID {uid} BODY[]<0> {{{}}}\r\n{raw})",
                raw.len()
            ))
            .await;
            self.send(&format!("{tag} OK done")).await;
        }

        /// Starts the IDLE the client asks for and returns its tag.
        async fn idle(&mut self) -> String {
            let tag = self.expect("IDLE").await;
            self.send("+ idling").await;
            tag
        }

        /// Ends the IDLE of `tag` once the client asks for it.
        async fn done(&mut self, tag: &str) {
            assert_eq!(self.line().await, "DONE");
            self.send(&format!("{tag} OK done")).await;
        }
    }

    fn fetched((sequence, uid): (u32, u32)) -> String {
        format!("* {sequence} FETCH (UID {uid} INTERNALDATE \"16-Dec-2026 12:00:00 +0000\")")
    }

    /// The message the server stores under `uid`.
    fn stored(uid: u32) -> String {
        format!("Subject: mail {uid}\r\n\r\nThe body of mail {uid}.\r\n")
    }

    /// What a watcher did until the script of a test ended.
    struct Watched {
        /// The messages handed on, in order.
        mails: Vec<Mail>,
        /// The cursors recorded, in order.
        cursors: Vec<Cursor>,
        /// When each connection was asked for.
        connections: Vec<Instant>,
    }

    impl Watched {
        fn uids(&self) -> Vec<u32> {
            self.mails.iter().map(|mail| mail.uid).collect()
        }
    }

    async fn run(connections: Vec<DuplexStream>, script: impl Future<Output = ()>) -> Watched {
        run_from(None, connections, script).await
    }

    /// Runs a watcher that starts with `cursor` over the connections, in order, until the
    /// script ends. A watcher that asks for one more connection waits for it forever.
    async fn run_from(
        cursor: Option<Cursor>,
        connections: Vec<DuplexStream>,
        script: impl Future<Output = ()>,
    ) -> Watched {
        let account = Account {
            name: "test".to_owned(),
            host: String::new(),
            user: "someone".to_owned(),
            password: "secret".to_owned(),
        };
        let mut connections = connections.into_iter();
        let asked = RefCell::new(Vec::new());
        let mails = RefCell::new(Vec::new());
        let cursors = RefCell::new(Vec::new());
        let watcher = watch(
            &account,
            cursor,
            async || -> Result<DuplexStream> {
                asked.borrow_mut().push(Instant::now());
                match connections.next() {
                    Some(connection) => Ok(connection),
                    None => pending().await,
                }
            },
            |cursor| cursors.borrow_mut().push(cursor),
            async |mail: &Mail| {
                mails.borrow_mut().push(Mail {
                    raw: mail.raw.clone(),
                    ..*mail
                });
            },
        );
        tokio::select! {
            never = watcher => match never {},
            () = script => {}
        }
        Watched {
            mails: mails.into_inner(),
            cursors: cursors.into_inner(),
            connections: asked.into_inner(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn mail_that_arrives_during_an_idle_is_handed_on() {
        let (client, mut server) = Server::pair();
        let watched = run(vec![client], async {
            server.open(7, 6).await;
            server.fetch(6, &[(3, 5)]).await;
            let idle = server.idle().await;
            server.send("* 4 EXISTS").await;
            server.done(&idle).await;
            server.fetch(6, &[(4, 6)]).await;
            server.mail(4, 6).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.uids(), [6]);
        assert_eq!(watched.mails[0].received, Some(1_797_422_400));
        assert_eq!(watched.mails[0].raw, stored(6).as_bytes());
    }

    #[tokio::test(start_paused = true)]
    async fn a_watcher_given_a_cursor_hands_on_the_mail_after_it() {
        let (client, mut server) = Server::pair();
        let cursor = Cursor {
            validity: 7,
            uid: 5,
        };
        let watched = run_from(Some(cursor), vec![client], async {
            server.open(7, 8).await;
            server.fetch(6, &[(4, 6), (5, 7)]).await;
            server.mail(4, 6).await;
            server.mail(5, 7).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.uids(), [6, 7]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_cursor_of_another_numbering_is_replaced_by_the_newest_message() {
        let (client, mut server) = Server::pair();
        let cursor = Cursor {
            validity: 1,
            uid: 100,
        };
        run_from(Some(cursor), vec![client], async {
            server.open(7, 6).await;
            server.fetch(6, &[(3, 5)]).await;
            server.idle().await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_message_deleted_before_it_is_read_is_passed_over() {
        let (client, mut server) = Server::pair();
        let watched = run(vec![client], async {
            server.open(7, 6).await;
            server.fetch(6, &[(4, 6), (5, 7)]).await;
            server
                .answer(
                    &format!("UID FETCH 6 (UID BODY.PEEK[]<0.{MAIL_LIMIT}>)"),
                    &[],
                )
                .await;
            server.mail(5, 7).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.uids(), [7]);
    }

    #[tokio::test(start_paused = true)]
    async fn mail_announced_during_a_fetch_is_fetched_before_the_idle() {
        let (client, mut server) = Server::pair();
        let watched = run(vec![client], async {
            server.open(7, 6).await;
            server
                .answer(
                    &format!("UID FETCH 6:* {FETCH}"),
                    &[&fetched((3, 5)), "* 4 EXISTS"],
                )
                .await;
            server.fetch(6, &[(4, 6)]).await;
            server.mail(4, 6).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.uids(), [6]);
    }

    #[tokio::test(start_paused = true)]
    async fn mail_announced_before_the_idle_starts_ends_it_at_once() {
        let (client, mut server) = Server::pair();
        let watched = run(vec![client], async {
            server.open(7, 6).await;
            server.fetch(6, &[(3, 5)]).await;
            let idle = server.expect("IDLE").await;
            server.send("* 4 EXISTS").await;
            server.send("+ idling").await;
            let started = Instant::now();
            server.done(&idle).await;
            assert_eq!(started.elapsed(), Duration::ZERO);
            server.fetch(6, &[(4, 6)]).await;
            server.mail(4, 6).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.uids(), [6]);
    }

    #[tokio::test(start_paused = true)]
    async fn mail_that_arrived_while_disconnected_is_handed_on_in_order() {
        let (first, mut dropped) = Server::pair();
        let (second, mut server) = Server::pair();
        let watched = run(vec![first, second], async {
            dropped.open(7, 6).await;
            dropped.fetch(6, &[(3, 5)]).await;
            dropped.idle().await;
            drop(dropped);
            server.open(7, 8).await;
            server.fetch(6, &[(5, 7), (4, 6)]).await;
            server.mail(4, 6).await;
            server.mail(5, 7).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.uids(), [6, 7]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_renumbered_inbox_is_watched_from_its_newest_message() {
        let (first, mut dropped) = Server::pair();
        let (second, mut server) = Server::pair();
        let watched = run(vec![first, second], async {
            dropped.open(7, 6).await;
            dropped.fetch(6, &[(3, 5)]).await;
            dropped.idle().await;
            drop(dropped);
            server.open(8, 3).await;
            server.fetch(3, &[(2, 2)]).await;
            let idle = server.idle().await;
            server.send("* 3 EXISTS").await;
            server.done(&idle).await;
            server.fetch(3, &[(3, 3)]).await;
            server.mail(3, 3).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.uids(), [3]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_keepalive_neither_ends_an_idle_nor_extends_it() {
        let (client, mut server) = Server::pair();
        run(vec![client], async {
            server.open(7, 6).await;
            server.fetch(6, &[(3, 5)]).await;
            let idle = server.idle().await;
            let started = Instant::now();
            sleep(IDLE_LIMIT / 2).await;
            server.send("* OK Still here").await;
            server.done(&idle).await;
            assert_eq!(started.elapsed(), IDLE_LIMIT);
            server.fetch(6, &[(3, 5)]).await;
            server.idle().await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_the_server_ends_is_followed_by_another() {
        let (first, mut ended) = Server::pair();
        let (second, mut server) = Server::pair();
        let watched = run(vec![first, second], async {
            ended.open(7, 6).await;
            ended.fetch(6, &[(3, 5)]).await;
            ended.idle().await;
            ended.send("* BYE idle for too long").await;
            server.open(7, 6).await;
            server.fetch(6, &[(3, 5)]).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.connections[1] - watched.connections[0], RETRY_MIN);
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_that_takes_longer_than_a_command_is_waited_for() {
        let (client, mut server) = Server::pair();
        let cursor = Cursor {
            validity: 7,
            uid: 5,
        };
        let watched = run_from(Some(cursor), vec![client], async {
            server.open(7, 7).await;
            server.fetch(6, &[(4, 6)]).await;
            server.mail_after(COMMAND_TIMEOUT * 2, 4, 6).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.uids(), [6]);
        assert_eq!(watched.connections.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_the_server_withholds_is_left_for_another_connection() {
        let (first, mut withholding) = Server::pair();
        let (second, mut server) = Server::pair();
        let cursor = Cursor {
            validity: 7,
            uid: 5,
        };
        let watched = run_from(Some(cursor), vec![first, second], async {
            withholding.open(7, 7).await;
            withholding.fetch(6, &[(4, 6)]).await;
            withholding.expect(&body_of(6)).await;
            server.open(7, 7).await;
        })
        .await;
        assert_eq!(
            watched.connections[1] - watched.connections[0],
            BODY_TIMEOUT + RETRY_MIN
        );
        assert_eq!(watched.uids(), [0; 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_stays_silent_is_left_for_another_connection() {
        let (first, _silent) = Server::pair();
        let (second, mut server) = Server::pair();
        run(vec![first, second], async {
            server.open(7, 6).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn each_retry_waits_twice_as_long_until_a_session_settles() {
        let pairs: Vec<_> = (0..5).map(|_| Server::pair()).collect();
        let (clients, mut servers): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
        let mut settled = servers.remove(3);
        let mut last = servers.remove(3);
        // The first three servers close their connections before greeting.
        drop(servers);
        let watched = run(clients, async {
            settled.open(7, 6).await;
            settled.fetch(6, &[(3, 5)]).await;
            settled.idle().await;
            sleep(SETTLED).await;
            drop(settled);
            last.open(7, 6).await;
        })
        .await;
        let waits: Vec<Duration> = watched
            .connections
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .collect();
        assert_eq!(
            waits,
            [RETRY_MIN, RETRY_MIN * 2, RETRY_MIN * 4, SETTLED + RETRY_MIN]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_watcher_records_the_cursor_it_starts_from_and_each_it_moves_to() {
        let (client, mut server) = Server::pair();
        let watched = run(vec![client], async {
            server.open(7, 6).await;
            server.fetch(6, &[(4, 6), (5, 7)]).await;
            server.mail(4, 6).await;
            server.mail(5, 7).await;
            server.idle().await;
        })
        .await;
        let uids: Vec<u32> = watched.cursors.iter().map(|cursor| cursor.uid).collect();
        assert_eq!(uids, [5, 6, 7]);
        assert!(watched.cursors.iter().all(|cursor| cursor.validity == 7));
    }

    #[tokio::test(start_paused = true)]
    async fn a_watcher_given_a_cursor_of_this_numbering_records_none_before_mail() {
        let (client, mut server) = Server::pair();
        let cursor = Cursor {
            validity: 7,
            uid: 5,
        };
        let watched = run_from(Some(cursor), vec![client], async {
            server.open(7, 6).await;
            server.fetch(6, &[(3, 5)]).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.cursors, []);
    }

    #[tokio::test(start_paused = true)]
    async fn a_message_without_a_usable_date_is_handed_on_without_one() {
        let (client, mut server) = Server::pair();
        let watched = run(vec![client], async {
            server.open(7, 6).await;
            server
                .answer(
                    &format!("UID FETCH 6:* {FETCH}"),
                    &[
                        "* 4 FETCH (UID 6)",
                        "* 5 FETCH (UID 7 INTERNALDATE \"once upon a time\")",
                    ],
                )
                .await;
            server.mail(4, 6).await;
            server.mail(5, 7).await;
            server.idle().await;
        })
        .await;
        assert_eq!(watched.uids(), [6, 7]);
        assert_eq!(watched.mails[0].received, None);
        assert_eq!(watched.mails[1].received, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_fetch_the_server_refuses_ends_the_session() {
        let (first, mut refusing) = Server::pair();
        let (second, _next) = Server::pair();
        let watched = run(vec![first, second], async {
            refusing.open(7, 6).await;
            let tag = refusing.expect(&format!("UID FETCH 6:* {FETCH}")).await;
            refusing.send(&format!("{tag} NO unavailable")).await;
            sleep(RETRY_MIN * 2).await;
        })
        .await;
        assert_eq!(watched.connections.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_the_server_ends_is_followed_by_another_session_at_once() {
        let (first, mut ending) = Server::pair();
        let (second, _next) = Server::pair();
        let watched = run(vec![first, second], async {
            ending.open(7, 6).await;
            ending.fetch(6, &[(3, 5)]).await;
            let idle = ending.idle().await;
            ending.send(&format!("{idle} NO idled for too long")).await;
            sleep(RETRY_MIN * 2).await;
        })
        .await;
        assert_eq!(watched.connections.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_that_fails_before_it_watches_does_not_start_the_waits_over() {
        let pairs: Vec<_> = (0..4).map(|_| Server::pair()).collect();
        let (clients, mut servers): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
        let _last = servers.pop();
        let mut silent = servers.pop().expect("the third server");
        // The first two servers close their connections before greeting.
        drop(servers);
        let watched = run(clients, async {
            silent.open(7, 6).await;
            silent.expect(&format!("UID FETCH 6:* {FETCH}")).await;
            sleep(COMMAND_TIMEOUT + RETRY_MIN * 5).await;
        })
        .await;
        let waits: Vec<Duration> = watched
            .connections
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .collect();
        assert_eq!(
            waits,
            [RETRY_MIN, RETRY_MIN * 2, COMMAND_TIMEOUT + RETRY_MIN * 4]
        );
    }
}
