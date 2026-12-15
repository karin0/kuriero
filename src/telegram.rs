//! Sends the message of a mail to the chat through the Bot API.

use std::time::Duration;

use frankenstein::client_reqwest::Bot;
use frankenstein::methods::SendRichMessageParams;
use frankenstein::response::{ErrorResponse, ResponseParameters};
use frankenstein::rich_message::InputRichMessage;
use frankenstein::{AsyncTelegramApi, Error, reqwest};
use log::warn;
use serde::de::IgnoredAny;
use tokio::time::sleep;

use crate::render::{Report, escape};

const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_mins(10);

pub fn bot(api_base: &str, token: &str) -> Bot {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_mins(1))
        .build()
        .expect("an HTTP client");
    Bot::builder()
        .api_url(format!("{api_base}/bot{token}"))
        .client(client)
        .build()
}

/// Posts a rich message. An answer of success counts as sent whatever it holds, since a
/// server of another version of the Bot API can answer with a message this version of
/// frankenstein cannot read, and a mail counted as failed then is sent again without end.
pub async fn post(bot: &Bot, message: &SendRichMessageParams) -> Result<(), Error> {
    bot.request::<_, IgnoredAny>("sendRichMessage", Some(message))
        .await
        .map(drop)
}

/// Sends the report of a mail to `chat` with `post`, and returns once Telegram has taken
/// it. Where Telegram refuses the report for good, a notice with its head is sent in
/// its place. A call that fails otherwise is made again, after the wait Telegram names
/// or else a wait that doubles, for as long as it takes.
pub async fn send(
    chat: i64,
    report: &Report,
    mut post: impl AsyncFnMut(&SendRichMessageParams) -> Result<(), Error>,
) {
    let message = |html: String| {
        SendRichMessageParams::builder()
            .chat_id(chat)
            .rich_message(InputRichMessage::builder().html(html).build())
            .build()
    };
    let whole = message(format!("{}\n{}", report.head, report.body));
    let mut retry = RETRY_MIN;
    loop {
        let Err(mut error) = post(&whole).await else {
            return;
        };
        if let Some(reason) = refusal(&error) {
            warn!("{error}, sending a notice in place of the mail");
            let notice = message(format!(
                "{}\n<p><i>Telegram refused the text of this mail: {}</i></p>",
                report.head,
                escape(reason)
            ));
            // A notice Telegram refuses as well leaves the chat as the cause, and the
            // mail is tried again once the chat takes messages.
            match post(&notice).await {
                Ok(()) => return,
                Err(second) => error = second,
            }
        }
        let wait = match error {
            Error::Api(ErrorResponse {
                parameters:
                    Some(ResponseParameters {
                        retry_after: Some(seconds),
                        ..
                    }),
                ..
            }) => Duration::from_secs(seconds.into()),
            _ => retry,
        };
        warn!("{error}, sending again in {} s", wait.as_secs());
        sleep(wait).await;
        retry = (retry * 2).min(RETRY_MAX);
    }
}

/// Why Telegram refused a call for good, where it did. A call it refuses for the rate of
/// the calls is taken once that rate allows it.
fn refusal(error: &Error) -> Option<&str> {
    match error {
        Error::Api(ErrorResponse {
            error_code: 400..=428 | 430..=499,
            description,
            ..
        }) => Some(description),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use frankenstein::Error;
    use frankenstein::methods::SendRichMessageParams;
    use frankenstein::response::{ErrorResponse, ResponseParameters};
    use frankenstein::rich_message::InputRichMessage;
    use frankenstein::types::ChatId;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::{Duration, Instant};

    use super::{RETRY_MAX, RETRY_MIN, bot, post, send};
    use crate::render::Report;

    fn failure(code: u64, retry_after: Option<u16>) -> Error {
        Error::Api(ErrorResponse {
            ok: false,
            description: "refused <here>".to_owned(),
            error_code: code,
            parameters: retry_after.map(|seconds| ResponseParameters {
                migrate_to_chat_id: None,
                retry_after: Some(seconds),
            }),
        })
    }

    /// Sends a report to a Telegram that answers the calls with `answers`, in order, and
    /// then takes every call. It returns the HTML of each call with the time since the
    /// first.
    async fn sent(answers: Vec<Error>) -> Vec<(String, Duration)> {
        let report = Report {
            head: "<p>head</p>".to_owned(),
            body: "<p>body</p>\n".to_owned(),
        };
        let mut answers: VecDeque<Error> = answers.into();
        let mut calls = Vec::new();
        let started = Instant::now();
        send(42, &report, async |params: &SendRichMessageParams| {
            assert_eq!(params.chat_id, Some(ChatId::Integer(42)));
            let html = params.rich_message.html.clone().expect("a message in HTML");
            calls.push((html, started.elapsed()));
            answers.pop_front().map_or(Ok(()), Err)
        })
        .await;
        calls
    }

    fn waits(calls: &[(String, Duration)]) -> Vec<Duration> {
        calls
            .windows(2)
            .map(|pair| pair[1].1.saturating_sub(pair[0].1))
            .collect()
    }

    const WHOLE: &str = "<p>head</p>\n<p>body</p>\n";
    const NOTICE: &str =
        "<p>head</p>\n<p><i>Telegram refused the text of this mail: refused &lt;here&gt;</i></p>";

    #[tokio::test(start_paused = true)]
    async fn a_report_goes_to_the_chat_as_one_rich_message() {
        let calls = sent(Vec::new()).await;
        assert_eq!(calls, [(WHOLE.to_owned(), Duration::ZERO)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_report_telegram_holds_back_is_sent_again_after_the_wait_it_names() {
        let calls = sent(vec![failure(429, Some(7))]).await;
        assert_eq!(waits(&calls), [Duration::from_secs(7)]);
        assert_eq!(calls[1].0, WHOLE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_without_a_named_wait_is_retried_after_a_doubling_wait() {
        let failures = (0..12).map(|_| failure(502, None)).collect();
        let calls = sent(failures).await;
        let waits = waits(&calls);
        assert_eq!(waits[..3], [RETRY_MIN, RETRY_MIN * 2, RETRY_MIN * 4]);
        assert_eq!(waits[10..], [RETRY_MAX, RETRY_MAX]);
        assert!(calls.iter().all(|(html, _)| html == WHOLE));
    }

    #[tokio::test(start_paused = true)]
    async fn a_report_telegram_refuses_for_good_is_replaced_by_a_notice_at_once() {
        let calls = sent(vec![failure(400, None)]).await;
        let sent: Vec<&str> = calls.iter().map(|(html, _)| html.as_str()).collect();
        assert_eq!(sent, [WHOLE, NOTICE]);
        assert_eq!(waits(&calls), [Duration::ZERO]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_chat_that_refuses_the_notice_as_well_is_tried_again_with_the_report() {
        let calls = sent(vec![failure(403, None), failure(403, None)]).await;
        let sent: Vec<&str> = calls.iter().map(|(html, _)| html.as_str()).collect();
        assert_eq!(sent, [WHOLE, NOTICE, WHOLE]);
        assert_eq!(waits(&calls), [Duration::ZERO, RETRY_MIN]);
    }

    #[tokio::test]
    async fn an_answer_of_success_counts_as_sent_whatever_it_holds() {
        const ANSWER: &str = r#"{"ok":true,"result":{"message_id":1,"rich_message":{"blocks":[{"type":"block_of_a_later_version"}]}}}"#;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("a connection");
            let mut request = Vec::new();
            // The request ends with the JSON object of the message.
            while !request.ends_with(b"}}") {
                assert_ne!(stream.read_buf(&mut request).await.expect("a request"), 0);
            }
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{ANSWER}",
                ANSWER.len()
            );
            stream
                .write_all(answer.as_bytes())
                .await
                .expect("an answer");
        });
        let message = SendRichMessageParams::builder()
            .chat_id(1)
            .rich_message(InputRichMessage::builder().html("<p>Hi</p>").build())
            .build();
        post(&bot(&base, "token"), &message)
            .await
            .expect("a sent message");
        server.await.expect("a server that answered");
    }
}
