//! Lays a mail out as the Telegram messages that report it.

use frankenstein::types::{MessageEntity, MessageEntityType};
use log::warn;
use mail_parser::{Mailbox, MessageParser, MessageRef, PartKind};

/// The most code points Telegram takes as the text of one message.
const LIMIT: usize = 4096;
/// html2text breaks lines at this width, and Telegram wraps a line itself, so the width
/// is one no paragraph reaches.
const WIDTH: usize = 1 << 20;

/// The text of one Telegram message and its formatting.
pub struct Text {
    pub text: String,
    pub entities: Vec<MessageEntity>,
}

/// The messages that report a mail of `account`: its subject in bold, its sender and
/// the account, and its text, cut into as many messages as its length takes.
pub fn render(account: &str, raw: &[u8]) -> Vec<Text> {
    let message = MessageParser::default().parse(raw);
    let message = message.as_ref().map(mail_parser::Message::root);
    let subject = message
        .and_then(|message| message.subject())
        .map(|subject| subject.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|subject| !subject.is_empty())
        .unwrap_or_else(|| "(no subject)".to_owned());
    let sender = message
        .and_then(|message| message.from())
        .and_then(|from| from.first())
        .map_or_else(|| "(unknown sender)".to_owned(), |sender| named(&sender));
    let mut body = String::new();
    for part in message.iter().flat_map(MessageRef::text_body) {
        let Some(text) = part.text() else {
            continue;
        };
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        match part.kind() {
            PartKind::Html => body.push_str(&plain(&text)),
            _ => body.push_str(&text),
        }
    }

    let subject = printable(&subject);
    let text = printable(&format!("{subject}\n{sender} · {account}\n\n{body}"));
    let mut texts: Vec<Text> = split(&text)
        .into_iter()
        .map(|piece| Text {
            text: piece.to_owned(),
            entities: Vec::new(),
        })
        .collect();
    let first = &mut texts[0];
    let bold = units(&subject).min(units(&first.text));
    first.entities.push(
        MessageEntity::builder()
            .type_field(MessageEntityType::Bold)
            .offset(0)
            .length(bold)
            .build(),
    );
    texts
}

fn named(sender: &Mailbox) -> String {
    match (sender.name(), sender.address()) {
        (Some(name), Some(address)) => format!("{name} <{address}>"),
        (Some(only), None) | (None, Some(only)) => only.to_owned(),
        (None, None) => "(unknown sender)".to_owned(),
    }
}

/// The text of an HTML part, with the target of each link listed at its end.
fn plain(html: &str) -> String {
    html2text::config::plain()
        .link_footnotes(true)
        .no_table_borders()
        .string_from_read(html.as_bytes(), WIDTH)
        .unwrap_or_else(|error| {
            warn!("an HTML part is shown as it is: {error}");
            html.to_owned()
        })
}

/// The text without the control characters a mail can carry, apart from line breaks and
/// tabs.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// The length of a text in UTF-16 code units, which the offsets of an entity count.
fn units(text: &str) -> u16 {
    u16::try_from(text.encode_utf16().count()).unwrap_or(u16::MAX)
}

/// Cuts a text into pieces of at most `LIMIT` code points. A piece ends at the last
/// blank line of its second half, or else at the last line break there, or else at the
/// last space, and a text without any of them is cut at the limit.
fn split(text: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = text.trim();
    while let Some((limit, _)) = rest.char_indices().nth(LIMIT) {
        let half = rest.char_indices().nth(LIMIT / 2).map_or(0, |(at, _)| at);
        let cut = ["\n\n", "\n", " "]
            .iter()
            .find_map(|gap| rest[half..limit].rfind(gap))
            .map_or(limit, |at| half + at);
        pieces.push(rest[..cut].trim_end());
        rest = rest[cut..].trim_start();
    }
    pieces.push(rest);
    pieces.retain(|piece| !piece.is_empty());
    pieces
}

#[cfg(test)]
mod tests {
    use frankenstein::types::MessageEntityType;

    use super::{LIMIT, render, split};

    fn fixture(name: &str) -> Vec<u8> {
        let path = format!("{}/tests/mails/{name}.eml", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&path).unwrap_or_else(|error| panic!("{path}: {error}"))
    }

    fn texts(name: &str) -> Vec<String> {
        render("gmx", &fixture(name))
            .into_iter()
            .map(|text| text.text)
            .collect()
    }

    #[test]
    fn a_plain_mail_shows_its_subject_its_sender_the_account_and_its_text() {
        assert_eq!(
            texts("plain"),
            ["Lunch on Friday\n\
              Alice Example <alice@example.com> · gmx\n\
              \n\
              Hi,\n\
              \n\
              are you free on Friday at noon?\n\
              \n\
              Alice"]
        );
    }

    #[test]
    fn the_subject_is_bold() {
        let first = render("gmx", &fixture("encoded")).remove(0);
        assert!(first.text.starts_with("日本語の件名 🎉\n"));
        let [bold] = &first.entities[..] else {
            panic!("one entity");
        };
        assert_eq!(bold.type_field, MessageEntityType::Bold);
        // Seven characters in the basic plane, and an emoji of two code units.
        assert_eq!((bold.offset, bold.length), (0, 9));
    }

    #[test]
    fn encoded_headers_and_a_legacy_charset_are_decoded() {
        assert_eq!(
            texts("encoded"),
            ["日本語の件名 🎉\n\
              山田 太郎 <taro@example.jp> · gmx\n\
              \n\
              こんにちは。\n\
              明日の会議は十時からです。"]
        );
    }

    #[test]
    fn the_text_alternative_is_shown_in_place_of_the_html() {
        assert_eq!(
            texts("alternative"),
            ["Your order\n\
              Shop <orders@example.com> · gmx\n\
              \n\
              Thanks for your order #1234."]
        );
    }

    #[test]
    fn a_mail_of_html_alone_is_shown_as_text_with_the_targets_of_its_links() {
        assert_eq!(
            texts("html"),
            ["Confirm your address\n\
              noreply@example.com · gmx\n\
              \n\
              # Welcome\n\
              \n\
              Please [confirm your address][1] within **24 hours**.\n\
              \n\
              [1]: https://example.com/confirm?token=abc"]
        );
    }

    #[test]
    fn an_attachment_is_left_out() {
        assert_eq!(
            texts("attachment"),
            ["Report\n\
              Bob <bob@example.com> · gmx\n\
              \n\
              The report is attached."]
        );
    }

    #[test]
    fn a_mail_without_subject_sender_or_text_still_shows_the_account() {
        assert_eq!(texts("bare"), ["(no subject)\n(unknown sender) · gmx"]);
        assert_eq!(
            render("gmx", b"")[0].text,
            "(no subject)\n(unknown sender) · gmx"
        );
    }

    #[test]
    fn a_long_text_is_cut_at_a_blank_line_into_messages_telegram_takes() {
        let paragraph = "word ".repeat(300);
        let body = [paragraph.trim(); 5].join("\n\n");
        let raw = format!("Subject: Long\r\nFrom: a@example.com\r\n\r\n{body}\r\n");
        let texts = render("gmx", raw.as_bytes());
        let lengths: Vec<usize> = texts.iter().map(|text| text.text.chars().count()).collect();
        assert_eq!(lengths.len(), 3);
        assert!(lengths.iter().all(|length| *length <= LIMIT));
        assert!(texts[0].text.ends_with("word"));
        assert!(texts[1].text.starts_with("word") && texts[1].text.ends_with("word"));
        assert_eq!(texts[1].entities.len(), 0);
        let joined: Vec<&str> = texts.iter().map(|text| text.text.as_str()).collect();
        assert_eq!(
            joined.join("\n\n"),
            format!("Long\na@example.com · gmx\n\n{body}")
        );
    }

    #[test]
    fn a_text_without_a_gap_is_cut_at_the_limit() {
        let text = "字".repeat(LIMIT * 2 + 1);
        let pieces = split(&text);
        let lengths: Vec<usize> = pieces.iter().map(|piece| piece.chars().count()).collect();
        assert_eq!(lengths, [LIMIT, LIMIT, 1]);
    }

    #[test]
    fn control_characters_are_dropped() {
        let raw = b"Subject: A\x07B\r\nFrom: a@example.com\r\n\r\none\x00two\x1b[0m\r\n";
        assert_eq!(
            render("gmx", raw)[0].text,
            "AB\na@example.com · gmx\n\nonetwo[0m"
        );
    }
}
