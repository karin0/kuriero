//! Sends the messages of a mail to the chat through the Bot API.

use std::time::Duration;

use frankenstein::client_reqwest::Bot;
use frankenstein::methods::SendMessageParams;
use frankenstein::response::{ErrorResponse, ResponseParameters};
use frankenstein::types::LinkPreviewOptions;
use frankenstein::{Error, reqwest};
use log::warn;
use tokio::time::sleep;

use crate::render::Text;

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

/// Sends the texts to `chat` in order, each with `post`, and returns once Telegram has
/// taken them all. A call that fails is made again, after the wait Telegram names or
/// else a wait that doubles, for as long as it takes.
pub async fn send(
    chat: i64,
    texts: &[Text],
    mut post: impl AsyncFnMut(&SendMessageParams) -> Result<(), Error>,
) {
    for text in texts {
        let params = SendMessageParams::builder()
            .chat_id(chat)
            .text(&text.text)
            .entities(text.entities.clone())
            .link_preview_options(LinkPreviewOptions::DISABLED)
            .build();
        let mut retry = RETRY_MIN;
        while let Err(error) = post(&params).await {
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
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use frankenstein::Error;
    use frankenstein::methods::SendMessageParams;
    use frankenstein::response::{ErrorResponse, ResponseParameters};
    use frankenstein::types::{ChatId, LinkPreviewOptions};
    use tokio::time::{Duration, Instant};

    use super::{RETRY_MAX, RETRY_MIN, send};
    use crate::render::{Text, render};

    fn refusal(code: u64, retry_after: Option<u16>) -> Error {
        Error::Api(ErrorResponse {
            ok: false,
            description: "refused".to_owned(),
            error_code: code,
            parameters: retry_after.map(|seconds| ResponseParameters {
                migrate_to_chat_id: None,
                retry_after: Some(seconds),
            }),
        })
    }

    fn text(text: &str) -> Text {
        Text {
            text: text.to_owned(),
            entities: Vec::new(),
        }
    }

    /// Sends the texts to a Telegram that answers the calls with `answers`, in order, and
    /// then takes every call. It returns each call with the time since the first.
    async fn sent(texts: &[Text], answers: Vec<Error>) -> Vec<(SendMessageParams, Duration)> {
        let mut answers: VecDeque<Error> = answers.into();
        let mut calls = Vec::new();
        let started = Instant::now();
        send(42, texts, async |params| {
            calls.push((params.clone(), started.elapsed()));
            answers.pop_front().map_or(Ok(()), Err)
        })
        .await;
        calls
    }

    fn waits(calls: &[(SendMessageParams, Duration)]) -> Vec<Duration> {
        calls
            .windows(2)
            .map(|pair| pair[1].1.saturating_sub(pair[0].1))
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_text_goes_to_the_chat_with_its_formatting_and_without_a_link_preview() {
        let texts = render(
            "gmx",
            b"Subject: Hello\r\nFrom: a@example.com\r\n\r\nSee https://example.com\r\n",
        );
        let calls = sent(&texts, Vec::new()).await;
        let [(params, _)] = &calls[..] else {
            panic!("one call");
        };
        assert_eq!(params.chat_id, Some(ChatId::Integer(42)));
        assert_eq!(params.text, texts[0].text);
        assert_eq!(params.entities.as_ref(), Some(&texts[0].entities));
        assert_eq!(
            params.link_preview_options,
            Some(LinkPreviewOptions::DISABLED)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_text_is_sent_again_after_the_wait_telegram_names() {
        let calls = sent(&[text("one")], vec![refusal(429, Some(7))]).await;
        assert_eq!(waits(&calls), [Duration::from_secs(7)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_without_a_named_wait_is_retried_after_a_doubling_wait() {
        let failures = (0..12).map(|_| refusal(502, None)).collect();
        let calls = sent(&[text("one")], failures).await;
        let waits = waits(&calls);
        assert_eq!(waits[..3], [RETRY_MIN, RETRY_MIN * 2, RETRY_MIN * 4]);
        assert_eq!(waits[10..], [RETRY_MAX, RETRY_MAX]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_next_text_waits_until_telegram_took_the_one_before() {
        let calls = sent(
            &[text("one"), text("two")],
            vec![refusal(400, None), refusal(502, None)],
        )
        .await;
        let order: Vec<&str> = calls
            .iter()
            .map(|(params, _)| params.text.as_str())
            .collect();
        assert_eq!(order, ["one", "one", "one", "two"]);
        assert_eq!(waits(&calls)[2], Duration::ZERO);
    }
}
