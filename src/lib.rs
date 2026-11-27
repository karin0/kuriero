//! A blocking client for the Telegram Bot API, with the types of the updates it polls.

use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

mod methods;
pub use methods::*;

/// How long one attempt at a call may take, on top of the wait a poll names.
const TIMEOUT: Duration = Duration::from_secs(30);
/// How long one attempt at a download may take, which covers Telegram's largest file of
/// 20 MB at 1 Mbit/s.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// A rejection Telegram would answer the same way stands, and the rest are worth asking
/// about again this many times. A retry can post a message twice when the answer to the
/// first was lost.
const ATTEMPTS: u32 = 3;
const BACKOFF: Duration = Duration::from_secs(1);
/// The longest wait a burst may name and still be asked about again. A longer one ends
/// the call, so the caller decides what to do rather than blocking for minutes.
const LONGEST_WAIT: Duration = Duration::from_secs(30);

pub struct Client {
    base: String,
    token: String,
    agent: ureq::Agent,
}

/// Why a call failed once every attempt it was worth was made.
#[derive(Debug)]
pub enum Error {
    /// Telegram refused the request, with the code and the reason it gave.
    Rejected { code: u16, description: String },
    /// The request or its answer never made it across, with the bot token masked.
    Transport(String),
    /// Telegram carried the call out, and its answer does not read as the method's type.
    Unreadable(serde_json::Error),
    /// A file on this machine could not be read or written.
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected { code, description } => write!(f, "{code} {description}"),
            Self::Transport(detail) => f.write_str(detail),
            Self::Unreadable(error) => write!(f, "unreadable result: {error}"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Error {}

impl Client {
    #[must_use]
    pub fn new(base: &str, token: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            // Telegram explains a rejection in the body of the failing response.
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            base: base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            agent,
        }
    }

    /// Calls the method `body` is for.
    ///
    /// # Errors
    ///
    /// Fails as [`Client::request`] does.
    pub fn send<M: Method>(&self, body: &M) -> Result<M::Response, Error> {
        self.request(M::NAME, TIMEOUT, |request| request.send_json(body))
    }

    /// One long poll for the messages and button presses since `offset`, which Telegram
    /// holds open for up to `timeout` seconds while nothing arrives. Each update is read
    /// on its own, after a trace-level log of it as Telegram sent it.
    ///
    /// # Errors
    ///
    /// Fails as [`Client::request`] does.
    pub fn get_updates(&self, offset: i64, timeout: u64) -> Result<Vec<Update>, Error> {
        let body = serde_json::json!({
            "offset": offset,
            "timeout": timeout,
            "allowed_updates": ["message", "callback_query"],
        });
        let updates: Vec<Value> = self.request(
            "getUpdates",
            TIMEOUT + Duration::from_secs(timeout),
            |request| request.send_json(&body),
        )?;
        Ok(updates
            .into_iter()
            .filter_map(|update| {
                log::trace!("{update}");
                serde_json::from_value(update)
                    .inspect_err(|error| log::warn!("update: {error}"))
                    .ok()
            })
            .collect())
    }

    /// Makes a request up to `ATTEMPTS` times, each bounded by `timeout`, and logs every
    /// failure it asks again after.
    ///
    /// # Errors
    ///
    /// [`Error::Rejected`] for a request Telegram refused and would refuse again, or
    /// still refused on the last attempt, [`Error::Transport`] for a request or an
    /// answer that never made it across on the last attempt, and [`Error::Unreadable`]
    /// for a call Telegram carried out whose answer does not read as `R`.
    pub fn request<R: DeserializeOwned>(
        &self,
        method: &str,
        timeout: Duration,
        send: impl Fn(
            ureq::RequestBuilder<ureq::typestate::WithBody>,
        ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<R, Error> {
        let url = format!("{}/bot{}/{method}", self.base, self.token);
        retried(method, |attempt| {
            let request = self
                .agent
                .post(&url)
                .config()
                .timeout_global(Some(timeout))
                .build();
            let mut response = send(request).map_err(|error| self.transport(&error, attempt))?;
            let status = response.status().as_u16();
            let body = response
                .body_mut()
                .read_to_string()
                .map_err(|error| self.transport(&error, attempt))?;
            if !(200..300).contains(&status) {
                return Err(rejection(status, &body, attempt));
            }
            serde_json::from_str::<Answer>(&body)
                .and_then(|answer| serde_json::from_value(answer.result))
                .map_err(|error| (Error::Unreadable(error), None))
        })
    }

    /// Saves the file at `file_path`, which `getFile` gave, as `to`. A local Bot API
    /// server gives the absolute path of the file on its own filesystem, which is
    /// copied, and Telegram gives a path to download.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] for a file that could not be copied or written, and otherwise as
    /// [`Client::request`] does.
    pub fn download(&self, file_path: &str, to: &Path) -> Result<(), Error> {
        if Path::new(file_path).is_absolute() {
            return fs::copy(file_path, to).map(drop).map_err(Error::Io);
        }
        let url = format!("{}/file/bot{}/{file_path}", self.base, self.token);
        retried("download", |attempt| {
            let mut response = self
                .agent
                .get(&url)
                .config()
                .timeout_global(Some(DOWNLOAD_TIMEOUT))
                .build()
                .call()
                .map_err(|error| self.transport(&error, attempt))?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                let body = response.body_mut().read_to_string().unwrap_or_default();
                return Err(rejection(status, &body, attempt));
            }
            let mut file = fs::File::create(to).map_err(|error| (Error::Io(error), None))?;
            let mut reader = response.body_mut().as_reader();
            let mut chunk = vec![0; 1 << 16];
            loop {
                let read = reader
                    .read(&mut chunk)
                    .map_err(|error| self.transport(&error, attempt))?;
                if read == 0 {
                    return Ok(());
                }
                file.write_all(&chunk[..read])
                    .map_err(|error| (Error::Io(error), None))?;
            }
        })
    }

    /// A request or an answer that never made it across, worth asking again after a
    /// backoff. ureq quotes the URL back in some errors, and the token rides in it.
    fn transport(&self, error: &impl fmt::Display, attempt: u32) -> (Error, Option<Duration>) {
        (
            Error::Transport(error.to_string().replace(&self.token, "***")),
            Some(backoff(attempt)),
        )
    }
}

/// Makes an attempt, numbered from 1, up to `ATTEMPTS` times while it fails with a
/// wait to ask again after, and logs every failure it asks again after.
fn retried<R>(
    method: &str,
    once: impl Fn(u32) -> Result<R, (Error, Option<Duration>)>,
) -> Result<R, Error> {
    let mut attempt = 1;
    loop {
        match once(attempt) {
            Ok(result) => return Ok(result),
            Err((error, Some(wait))) if attempt < ATTEMPTS => {
                log::warn!("{method}: {error}, retrying in {wait:?}");
                std::thread::sleep(wait);
                attempt += 1;
            }
            Err((error, _)) => return Err(error),
        }
    }
}

/// A refusal with HTTP status `code` and the answer `body`, with the wait to ask again
/// after where asking again can be answered differently.
fn rejection(code: u16, body: &str, attempt: u32) -> (Error, Option<Duration>) {
    // A proxy in front of Telegram can answer with a page of its own.
    let answer: Answer = serde_json::from_str(body).unwrap_or_default();
    let wait = retry_after(code, &answer, attempt);
    let error = Error::Rejected {
        code,
        description: answer.description.unwrap_or_default(),
    };
    (error, wait)
}

/// Telegram's answer to a call, which on a rejection gives its reason and, for a burst,
/// the wait it wants.
#[derive(Default, Deserialize)]
struct Answer {
    #[serde(default)]
    result: Value,
    description: Option<String>,
    parameters: Option<Parameters>,
}

#[derive(Deserialize)]
struct Parameters {
    retry_after: Option<u64>,
}

/// How long before asking again, for a rejection that asking again can answer
/// differently: a burst Telegram wants slowed down, which names the wait it wants, up
/// to `LONGEST_WAIT`, or a failure on its own side.
fn retry_after(code: u16, answer: &Answer, attempt: u32) -> Option<Duration> {
    match code {
        429 => answer
            .parameters
            .as_ref()
            .and_then(|parameters| parameters.retry_after)
            .map_or_else(
                || Some(backoff(attempt)),
                |seconds| Some(Duration::from_secs(seconds)).filter(|wait| *wait <= LONGEST_WAIT),
            ),
        500..600 => Some(backoff(attempt)),
        _ => None,
    }
}

/// Doubling, so three attempts span a few seconds rather than a burst of their own.
fn backoff(attempt: u32) -> Duration {
    BACKOFF * 2u32.pow(attempt - 1)
}

/// The id of a message a call sent or edited. A call that sends or edits a message reads
/// its answer as this alone, so a change that went out never fails its call over a
/// field the crate cannot read.
#[derive(Debug, Deserialize)]
pub struct Sent {
    #[serde(rename = "message_id")]
    pub id: i64,
}

/// A topic a call created, read as the id that messages sent to it name.
#[derive(Debug, Deserialize)]
pub struct ForumTopic {
    #[serde(rename = "message_thread_id")]
    pub id: i64,
}

/// One update of a poll. A message or a press that does not read as the types below is
/// logged and left out, so the update still moves the poll past it.
#[derive(Debug, Deserialize)]
pub struct Update {
    #[serde(rename = "update_id")]
    pub id: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub message: Option<Message>,
    #[serde(default, deserialize_with = "lenient")]
    pub callback_query: Option<CallbackQuery>,
}

/// A field that does not read as its type costs that field alone, with the reason
/// logged.
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value)
        .inspect_err(|error| log::warn!("update: {error}"))
        .ok()
        .flatten())
}

/// A message as Telegram delivers it. It serializes under Telegram's names, so it can
/// be handed on as it arrived.
#[derive(Debug, Serialize, Deserialize)]
pub struct Message {
    #[serde(rename = "message_id")]
    pub id: i64,
    pub date: i64,
    pub chat: Chat,
    pub from: Option<User>,
    #[serde(rename = "message_thread_id")]
    thread: Option<i64>,
    #[serde(rename = "is_topic_message", default)]
    in_topic: bool,
    pub text: Option<String>,
    #[serde(default)]
    pub entities: Vec<Entity>,
    pub caption: Option<String>,
    #[serde(default)]
    pub caption_entities: Vec<Entity>,
    /// The sizes Telegram scaled a photo to, smallest first.
    #[serde(default)]
    pub photo: Vec<PhotoSize>,
    pub document: Option<Document>,
    /// What every message of an album carries, since Telegram delivers each of its
    /// files as a message of its own.
    pub media_group_id: Option<String>,
    #[serde(rename = "reply_to_message")]
    pub replied: Option<Box<Message>>,
    /// The part of the message replied to that the sender quoted. A reply to a message
    /// of another chat carries the quote without `replied`.
    pub quote: Option<Quote>,
    #[serde(rename = "forum_topic_created")]
    pub opened: Option<TopicCreated>,
    #[serde(rename = "rich_message")]
    pub rich: Option<Rich>,
    #[serde(rename = "reply_markup")]
    pub keyboard: Option<Keyboard>,
}

impl Message {
    /// The topic the message is in. `message_thread_id` also numbers the reply threads
    /// of a group without topics, where nothing can be sent to one, so only a topic
    /// message's counts.
    #[must_use]
    pub fn topic(&self) -> Option<i64> {
        self.thread.filter(|_| self.in_topic)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Chat {
    pub id: i64,
    pub title: Option<String>,
    /// Whether the chat is a supergroup split into topics.
    #[serde(default)]
    pub is_forum: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct User {
    pub id: i64,
    pub first_name: String,
    pub last_name: Option<String>,
    pub username: Option<String>,
    /// Whether the bot has a main Mini App, which only `getMe` tells.
    #[serde(default)]
    pub has_main_web_app: bool,
    /// Whether the bot has topic mode on in its private chats, which only `getMe` tells.
    #[serde(default)]
    pub has_topics_enabled: bool,
}

/// One size of a photo. `file_id` names its file to the bot that received it, and
/// `file_unique_id` stays the same for every bot and every time the file is sent.
#[derive(Debug, Serialize, Deserialize)]
pub struct PhotoSize {
    pub file_id: String,
    pub file_unique_id: String,
}

/// A file sent as a file, under the name its sender gave it.
#[derive(Debug, Serialize, Deserialize)]
pub struct Document {
    pub file_id: String,
    pub file_unique_id: String,
    pub file_name: Option<String>,
}

/// What `getFile` gives for downloading a file with [`Client::download`].
#[derive(Debug, Deserialize)]
pub struct File {
    pub file_path: Option<String>,
}

/// A span of formatting in a text or a caption, counted in UTF-16 code units.
#[derive(Debug, Serialize, Deserialize)]
pub struct Entity {
    #[serde(rename = "type")]
    pub kind: String,
    pub offset: usize,
    pub length: usize,
    /// The address a `text_link` opens.
    pub url: Option<String>,
    /// The language a `pre` block names.
    pub language: Option<String>,
}

/// The part of a message that a reply quotes. A quote of a rich message leaves `text`
/// empty and carries the quoted part as `rich_texts`, which the Bot API documents
/// nowhere.
#[derive(Debug, Serialize, Deserialize)]
pub struct Quote {
    pub text: String,
    #[serde(default)]
    pub rich_texts: Vec<RichText>,
}

/// The service message that opened a topic.
#[derive(Debug, Serialize, Deserialize)]
pub struct TopicCreated {
    #[serde(rename = "is_name_implicit", default)]
    pub implicit: bool,
}

/// The blocks Telegram rendered a rich message into.
#[derive(Debug, Serialize, Deserialize)]
pub struct Rich {
    #[serde(default)]
    pub blocks: Vec<Block>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Block {
    #[serde(rename = "type")]
    pub kind: String,
    pub text: Option<RichText>,
}

/// Rich text, which Telegram writes as a bare string wherever it carries no formatting
/// of its own, and as an array of such pieces where it does.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RichText {
    Plain(String),
    Pieces(Vec<RichText>),
    Span(Span),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Span {
    #[serde(rename = "type")]
    pub kind: String,
    pub text: Option<Box<RichText>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Keyboard {
    pub inline_keyboard: Vec<Vec<Button>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Button {
    pub text: String,
    pub callback_data: Option<String>,
}

/// A press on an inline button. `message` is the one the button hangs from, and it is
/// absent once that message is too old for the bot to access.
#[derive(Debug, Serialize, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
    pub from: User,
    pub message: Option<Message>,
    pub data: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_message_is_in_a_topic_only_when_telegram_says_it_is_a_topic_message() {
        let message = |extra: Value| -> Message {
            let mut message = json!({"message_id": 1, "date": 0, "chat": {"id": 7}});
            message
                .as_object_mut()
                .expect("an object")
                .extend(extra.as_object().expect("an object").clone());
            serde_json::from_value(message).expect("a message")
        };
        assert_eq!(
            message(json!({"message_thread_id": 77, "is_topic_message": true})).topic(),
            Some(77)
        );
        assert_eq!(message(json!({"message_thread_id": 5})).topic(), None);
    }

    #[test]
    fn a_message_that_does_not_read_leaves_its_update_to_move_the_poll() {
        let update: Update = serde_json::from_value(
            json!({"update_id": 5, "message": {"message_id": 1, "text": "no chat"}}),
        )
        .expect("an update");
        assert_eq!(update.id, 5);
        assert!(update.message.is_none());
    }

    /// A server that gives each connection the next of `answers`, a status and a body,
    /// and returns the request line of each.
    fn server(
        answers: &'static [(u16, &'static str)],
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let served = std::thread::spawn(move || {
            let mut lines = Vec::new();
            for (status, answer) in answers {
                let (mut stream, _) = listener.accept().expect("accept");
                // Closing with part of the request unread resets the connection, so the
                // whole request is read before the answer.
                let mut request = Vec::new();
                let mut chunk = [0; 4096];
                while !whole(&request) {
                    let read = stream.read(&mut chunk).expect("a request");
                    request.extend_from_slice(&chunk[..read]);
                }
                write!(
                    stream,
                    "HTTP/1.1 {status} Answer\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .expect("an answer");
                let request = String::from_utf8_lossy(&request);
                lines.push(request.lines().next().unwrap_or_default().to_owned());
            }
            lines
        });
        (base, served)
    }

    /// Whether `request` holds its head and as much body as the head announces.
    fn whole(request: &[u8]) -> bool {
        let text = String::from_utf8_lossy(request);
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            return false;
        };
        let length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().expect("a length"))
            })
            .unwrap_or_default();
        body.len() >= length
    }

    #[test]
    fn a_burst_is_asked_about_again_after_the_wait_telegram_names() {
        let (base, served) = server(&[
            (
                429,
                r#"{"ok": false, "error_code": 429, "description": "slow down", "parameters": {"retry_after": 0}}"#,
            ),
            (200, r#"{"ok": true, "result": true}"#),
        ]);
        let client = Client::new(&base, "123:secret");
        assert!(
            client
                .send(&DeleteMessage {
                    chat_id: 1,
                    message_id: 2,
                })
                .expect("a result")
        );
        assert_eq!(served.join().expect("the server").len(), 2);
    }

    #[test]
    fn a_burst_naming_a_wait_past_the_longest_is_handed_to_the_caller() {
        let (base, served) = server(&[(
            429,
            r#"{"ok": false, "error_code": 429, "description": "slow down", "parameters": {"retry_after": 600}}"#,
        )]);
        let client = Client::new(&base, "123:secret");
        let error = client
            .send(&DeleteMessage {
                chat_id: 1,
                message_id: 2,
            })
            .expect_err("a rejection");
        assert!(matches!(error, Error::Rejected { code: 429, .. }));
        assert_eq!(served.join().expect("the server").len(), 1);
    }

    #[test]
    fn a_refused_request_is_asked_once() {
        let (base, served) = server(&[(
            400,
            r#"{"ok": false, "error_code": 400, "description": "Bad Request: message to delete not found"}"#,
        )]);
        let client = Client::new(&base, "123:secret");
        let error = client
            .send(&DeleteMessage {
                chat_id: 1,
                message_id: 2,
            })
            .expect_err("a rejection");
        assert!(matches!(
            error,
            Error::Rejected { code: 400, ref description } if description.contains("not found")
        ));
        assert_eq!(served.join().expect("the server").len(), 1);
    }

    #[test]
    fn a_page_of_a_proxy_is_judged_by_its_status() {
        let (base, served) = server(&[
            (502, "<html>Bad Gateway</html>"),
            (200, r#"{"ok": true, "result": true}"#),
        ]);
        let client = Client::new(&base, "123:secret");
        assert!(
            client
                .send(&DeleteMessage {
                    chat_id: 1,
                    message_id: 2,
                })
                .expect("a result")
        );
        assert_eq!(served.join().expect("the server").len(), 2);
    }

    #[test]
    fn a_call_carried_out_is_asked_once_even_when_its_result_does_not_read() {
        let (base, served) = server(&[(200, r#"{"ok": true, "result": {"message_id": "one"}}"#)]);
        let client = Client::new(&base, "123:secret");
        let error = client
            .send(&SendMessage::new(1, None, "hi"))
            .expect_err("an unreadable result");
        assert!(matches!(error, Error::Unreadable(_)));
        assert_eq!(served.join().expect("the server").len(), 1);
    }

    #[test]
    fn a_file_on_telegram_is_downloaded_and_one_on_a_local_server_copied() {
        let directory = std::env::temp_dir().join(format!("kuriero-{}", std::process::id()));
        fs::create_dir_all(&directory).expect("a directory");
        let (base, served) = server(&[(200, "the photo")]);
        let client = Client::new(&base, "123:secret");
        let downloaded = directory.join("downloaded");
        client
            .download("photos/file_0.jpg", &downloaded)
            .expect("a download");
        assert_eq!(
            served.join().expect("the server"),
            ["GET /file/bot123:secret/photos/file_0.jpg HTTP/1.1"]
        );
        assert_eq!(
            fs::read_to_string(&downloaded).expect("the file"),
            "the photo"
        );

        let copied = directory.join("copied");
        client
            .download(downloaded.to_str().expect("a UTF-8 path"), &copied)
            .expect("a copy");
        assert_eq!(fs::read_to_string(&copied).expect("the file"), "the photo");
        fs::remove_dir_all(&directory).expect("the directory removed");
    }

    #[test]
    fn a_download_telegram_refuses_is_asked_once() {
        let (base, served) = server(&[(
            404,
            r#"{"ok": false, "error_code": 404, "description": "Not Found"}"#,
        )]);
        let client = Client::new(&base, "123:secret");
        let error = client
            .download("photos/gone.jpg", Path::new("/nonexistent/gone.jpg"))
            .expect_err("a rejection");
        assert!(
            matches!(error, Error::Rejected { code: 404, .. }),
            "{error}"
        );
        assert_eq!(served.join().expect("the server").len(), 1);
    }

    #[test]
    fn a_transport_error_keeps_the_token_out_of_its_message() {
        let client = Client::new("http://bad host", "123:secret");
        let error = client.send(&GetMe).expect_err("an unreachable server");
        assert!(matches!(error, Error::Transport(_)));
        assert!(!error.to_string().contains("secret"), "{error}");
    }

    #[test]
    fn a_rejection_is_asked_about_again_only_when_the_answer_can_differ() {
        let rejection = |code, answer: Value| {
            let answer: Answer = serde_json::from_value(answer).expect("an answer");
            retry_after(code, &answer, 1)
        };
        assert_eq!(
            rejection(429, json!({"parameters": {"retry_after": 7}})),
            Some(Duration::from_secs(7))
        );
        assert_eq!(
            rejection(429, json!({"parameters": {"retry_after": 31}})),
            None
        );
        assert_eq!(rejection(429, json!({})), Some(BACKOFF));
        assert_eq!(rejection(502, json!({})), Some(BACKOFF));
        assert_eq!(rejection(400, json!({})), None);
        assert_eq!(backoff(3), BACKOFF * 4);
    }
}
