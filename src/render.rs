//! Lays a mail out as the rich message that reports it.

use html5ever::ParseOpts;
use html5ever::tendril::TendrilSink;
use mail_parser::{AddressList, MessageParser, MessagePart, PartKind, PartRole};
use scraper::{ElementRef, Html, HtmlTreeSink, Node, StrTendril};

/// The bytes of text a message holds at most, the head and the body together. Telegram
/// keeps about 35000 bytes of the text of a rich message and drops the rest without an
/// error.
const TEXT_LIMIT: usize = 30_000;
/// The blocks a body holds at most. Telegram refuses a rich message of more than 500.
const BLOCK_LIMIT: usize = 400;
/// The elements a mail nests inside each other at most. html5ever takes time that grows
/// with the square of the depth, 47 s for the 200000 `<div>` that fit into a mail.
const DEPTH_LIMIT: usize = 512;
/// The lines a body takes on a phone at most and is still shown unfolded.
const FOLD_LINES: usize = 8;
/// The bytes of text a phone shows on one line, about 40 Latin or 17 CJK characters.
const LINE_BYTES: usize = 50;
/// The bytes of HTML parsed between two checks of the depth.
const PARSE_STEP: usize = 4096;
/// The bytes each field of the head holds at most. The body takes the text the head leaves,
/// so a head without a limit could leave no room for it, and could be refused on its own
/// by Telegram, which takes at most 32768 characters.
const HEAD_LIMIT: usize = 1000;

/// The rich message that reports a mail, in the HTML Telegram takes.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    /// The subject in bold, then the senders, the recipients closed by the account as a
    /// hashtag, and the attachments.
    pub head: String,
    /// The text of the mail.
    pub body: String,
}

impl Report {
    /// The message in place of a mail of `account` that `render` failed on.
    pub fn failed(account: &str) -> Self {
        Self {
            head: format!(
                "<p><b>(unreadable mail)</b><br><b>To:</b> #{}</p>",
                escape(account)
            ),
            body: "<p><i>Kuriero failed to lay out this mail.</i></p>\n".to_owned(),
        }
    }
}

/// The message that reports a mail of `account`. It shows the HTML of a mail that has
/// one, since the text beside it is often a placeholder, and the text otherwise.
pub fn render(account: &str, raw: &[u8]) -> Report {
    let message = MessageParser::default().parse(raw);
    let message = message.as_ref().map(mail_parser::Message::root);
    let subject = message
        .and_then(|message| message.subject())
        .map(headed)
        .filter(|subject| !subject.is_empty())
        .unwrap_or_else(|| "(no subject)".to_owned());
    let mut lines = vec![format!("<b>{}</b>", escape(&subject))];
    let mut shown = subject.len();
    let from = message.and_then(|message| message.from());
    // Replies go elsewhere than to the sender only when the mail says so, which is worth a
    // line where it does.
    let reply_to = message
        .and_then(|message| message.reply_to())
        .filter(|reply_to| {
            reply_to.mailboxes().any(|mailbox| {
                !mailbox
                    .address()
                    .is_some_and(|address| from.as_ref().is_some_and(|from| from.contains(address)))
            })
        });
    // The body shows text alone, so every other part is named, except an image that the HTML
    // embeds by its Content-ID as a part of its layout.
    let attachments: Vec<&str> = message
        .into_iter()
        .flat_map(|message| message.parts())
        .filter(|part| matches!(part.role(), PartRole::MediaBody | PartRole::Attachment))
        .filter(|part| !(part.is_inline() && part.content_id().is_some()))
        .map(|part| part.attachment_name().unwrap_or("(unnamed)"))
        .collect();
    let to = listed(message.and_then(|message| message.to()));
    let to = format!("{to} #{account}");
    for (label, value) in [
        ("From", listed(from)),
        ("To", to.trim_start().to_owned()),
        ("Cc", listed(message.and_then(|message| message.cc()))),
        ("Reply-To", listed(reply_to)),
        ("Attachments", headed(&attachments.join(", "))),
    ] {
        if !value.is_empty() {
            lines.push(format!("<b>{label}:</b> {}", escape(&value)));
            shown += 1 + label.len() + 2 + value.len();
        }
    }
    let head = format!("<p>{}</p>", lines.join("<br>"));

    let mut body = String::new();
    for parts in [
        message.map(|message| message.html_body().collect::<Vec<_>>()),
        message.map(|message| message.text_body().collect::<Vec<_>>()),
    ] {
        if body.is_empty() {
            body = laid_out(&parts.unwrap_or_default(), TEXT_LIMIT - shown);
        }
    }
    Report { head, body }
}

/// The mailboxes of an address field as the head shows them, groups flattened.
fn listed(list: Option<AddressList>) -> String {
    let named: Vec<String> = list
        .iter()
        .flat_map(AddressList::mailboxes)
        .filter_map(|mailbox| match (mailbox.name(), mailbox.address()) {
            (Some(name), Some(address)) => Some(format!("{name} <{address}>")),
            (Some(only), None) | (None, Some(only)) => Some(only.to_owned()),
            (None, None) => None,
        })
        .collect();
    headed(&named.join(", "))
}

/// The text without the control characters a mail can carry, and with one space for each
/// run of white space, which is all Telegram shows of a run. A word joiner follows each `#`
/// that a digit does not, so Telegram takes no word of the mail for the hashtag of an
/// account, and a number such as an order number stays as written.
fn clean(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            if !cleaned.ends_with(' ') {
                cleaned.push(' ');
            }
        } else if !c.is_control() {
            cleaned.push(c);
            if c == '#' && !chars.peek().is_some_and(char::is_ascii_digit) {
                cleaned.push('\u{2060}');
            }
        }
    }
    cleaned
}

/// The text as the head shows it, within the limit of the head and with a mark where the
/// rest is left out. The characters that set the direction of the text after them are
/// dropped, since a subject or a name could turn the sender's address around with one.
fn headed(text: &str) -> String {
    let shown: String = clean(text)
        .chars()
        .filter(|c| !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let mut text = shown.trim().to_owned();
    if text.len() > HEAD_LIMIT {
        text.truncate(text.floor_char_boundary(HEAD_LIMIT));
        text.push('…');
    }
    text
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The body that shows the text and HTML parts among `parts`, in order.
fn laid_out(parts: &[MessagePart], limit: usize) -> String {
    let mut body = Body {
        limit,
        ..Body::default()
    };
    for part in parts {
        let Some(text) = part.text() else {
            continue;
        };
        if matches!(part.kind(), PartKind::Html) {
            let (document, deeper) = parsed(&text);
            body.document(&document);
            body.cut |= deeper;
        } else {
            for line in text.lines() {
                if line.trim().is_empty() {
                    body.end("p");
                } else {
                    body.line_break();
                    body.text(line);
                }
            }
        }
        body.end("p");
    }
    body.finish()
}

/// The document of the HTML of a mail, and whether the mail nests its elements deeper
/// than the limit. The parsing ends where it does.
fn parsed(html: &str) -> (Html, bool) {
    let mut parser = html5ever::parse_document(
        HtmlTreeSink::new(Html::new_document()),
        ParseOpts::default(),
    );
    let mut checked = 0;
    let mut rest = html;
    while !rest.is_empty() {
        let (step, after) = rest.split_at(rest.floor_char_boundary(PARSE_STEP));
        parser.process(StrTendril::from_slice(step));
        rest = after;
        let document = parser.tokenizer.sink.sink.0.borrow();
        let nodes = document.tree.nodes();
        let added = nodes.len() - checked;
        checked = nodes.len();
        let deeper = nodes
            .rev()
            .take(added)
            .any(|node| node.ancestors().nth(DEPTH_LIMIT).is_some());
        drop(document);
        if deeper {
            return (parser.finish(), true);
        }
    }
    (parser.finish(), false)
}

/// The inline formatting a rich message takes, by the tag written for each element.
fn inline(name: &str) -> Option<&'static str> {
    Some(match name {
        "b" | "strong" => "b",
        "i" | "em" => "i",
        "u" | "ins" => "u",
        "s" | "strike" | "del" => "s",
        "code" | "tt" | "kbd" | "samp" => "code",
        "sub" => "sub",
        "sup" => "sup",
        _ => return None,
    })
}

/// How the link of an element is opened, where Telegram can follow it.
fn link(element: ElementRef) -> Option<String> {
    let href = element.value().attr("href")?;
    let href: String = href
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect();
    let followed = ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| href.starts_with(scheme));
    (element.value().name() == "a" && followed).then(|| format!("<a href=\"{}\">", escape(&href)))
}

fn heading(name: &str) -> Option<&'static str> {
    Some(match name {
        "h1" => "h1",
        "h2" => "h2",
        "h3" => "h3",
        "h4" => "h4",
        "h5" => "h5",
        "h6" => "h6",
        _ => return None,
    })
}

/// Whether an element starts on a line of its own. The layout of a mail is built from
/// such elements, tables above all, and the body shows each as paragraphs.
fn block(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "caption"
            | "center"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "header"
            | "hgroup"
            | "hr"
            | "main"
            | "menu"
            | "nav"
            | "p"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
    )
}

/// The body of a rich message, built block by block within what Telegram takes.
#[derive(Default)]
struct Body {
    /// The finished blocks, each as its tag and its content.
    blocks: Vec<(&'static str, String)>,
    /// The lines the finished blocks take on a phone, as far as their text tells.
    lines: usize,
    /// The bytes of text the body holds at most.
    limit: usize,
    /// The bytes of text in the finished blocks and in `line`.
    bytes: usize,
    /// The bytes of text in the finished blocks.
    finished: usize,
    /// The content of the block being built.
    line: String,
    /// Whether `line` holds a character a reader can see.
    visible: bool,
    /// The inline elements open at this point, each as its tag and how it was opened, and
    /// each tag at most once.
    open: Vec<(&'static str, String)>,
    /// Whether the limits left a part of the mail out.
    cut: bool,
    /// The number of the next item of each list and item entered, where it has one.
    lists: Vec<Option<u32>>,
    /// The mark of the list item entered, until the first block of the item shows it.
    mark: Option<String>,
    /// The `pre` elements entered.
    preformatted: usize,
}

/// What ends an element of a mail after its content.
enum Ending {
    Nothing,
    /// The inline element opened last is closed.
    Inline,
    /// The block being built becomes the element of the tag.
    Block(&'static str),
    /// The block being built ends, and with it a list or an item of one.
    List,
    /// The block being built ends, and with it a `pre` element.
    Preformatted,
}

impl Body {
    /// Adds what the elements of a mail show. The elements entered are kept in a list,
    /// since a mail can nest its elements deeper than the call stack reaches.
    fn document(&mut self, document: &Html) {
        let mut entered = vec![(Ending::Nothing, document.tree.root().children())];
        while let Some((_, children)) = entered.last_mut() {
            let Some(node) = children.next() else {
                if let Some((ending, _)) = entered.pop() {
                    self.leave(&ending);
                }
                continue;
            };
            if let Some(element) = ElementRef::wrap(node) {
                if let Some(ending) = self.enter(element) {
                    entered.push((ending, node.children()));
                }
            } else if let Node::Text(text) = node.value() {
                if self.preformatted > 0 {
                    for (index, line) in text.split('\n').enumerate() {
                        if index > 0 {
                            self.line_break();
                        }
                        self.text(line);
                    }
                } else {
                    self.text(text);
                }
            }
        }
    }

    /// Adds what an element shows before its content, and returns what ends it, or
    /// `None` for an element whose content is left out.
    fn enter(&mut self, element: ElementRef) -> Option<Ending> {
        let name = element.value().name();
        // An element inside one of its own tag changes nothing a reader sees, and leaving
        // it out keeps the inline elements below the 16 levels of nesting that Telegram
        // takes, however deep a mail nests them.
        let inline = inline(name)
            .map(|tag| (tag, format!("<{tag}>")))
            .or_else(|| link(element).map(|opening| ("a", opening)))
            .filter(|(tag, _)| self.open.iter().all(|(open, _)| open != tag));
        Some(if let Some((tag, opening)) = inline {
            self.line.push_str(&opening);
            self.open.push((tag, opening));
            Ending::Inline
        } else if let Some(tag) = heading(name) {
            self.end("p");
            Ending::Block(tag)
        } else if matches!(name, "ul" | "ol") {
            let start = element
                .value()
                .attr("start")
                .and_then(|start| start.parse().ok());
            self.end("p");
            self.lists
                .push((name == "ol").then_some(start.unwrap_or(1)));
            Ending::List
        } else if name == "li" {
            self.end("p");
            self.mark = Some(match self.lists.last_mut().and_then(Option::as_mut) {
                Some(number) => {
                    let mark = format!("{number}. ");
                    *number = number.saturating_add(1);
                    mark
                }
                None => "• ".to_owned(),
            });
            self.lists.push(None);
            Ending::List
        } else if name == "pre" {
            self.end("p");
            self.preformatted += 1;
            Ending::Preformatted
        } else if block(name) {
            self.end("p");
            Ending::Block("p")
        } else if name == "br" {
            self.line_break();
            return None;
        } else if matches!(
            name,
            "head" | "style" | "script" | "title" | "template" | "noscript"
        ) {
            return None;
        } else {
            Ending::Nothing
        })
    }

    fn leave(&mut self, ending: &Ending) {
        match ending {
            Ending::Nothing => {}
            Ending::Inline => {
                let (tag, opening) = self.open.pop().expect("the element entered");
                // A block that ended inside the element opened it again for the next one.
                match self.line.strip_suffix(&opening) {
                    Some(line) => self.line.truncate(line.len()),
                    None => close(&mut self.line, tag),
                }
            }
            Ending::Block(tag) => self.end(tag),
            Ending::List => {
                self.lists.pop();
                self.mark = None;
                self.end("p");
            }
            Ending::Preformatted => {
                self.preformatted -= 1;
                self.end("p");
            }
        }
    }

    /// Adds text to the block being built, up to the limit of the body.
    fn text(&mut self, text: &str) {
        let mut text = clean(text);
        if !self.visible {
            text = text.trim_start().to_owned();
        }
        let room = self.limit.saturating_sub(self.bytes);
        if text.len() > room {
            let dropped = text.split_off(text.floor_char_boundary(room));
            self.cut |= dropped.chars().any(seen);
        }
        if !self.visible && text.chars().any(seen) {
            if let Some(mark) = self.mark.take() {
                self.bytes += mark.len();
                self.line.insert_str(0, &mark);
            }
            self.visible = true;
        }
        self.bytes += text.len();
        self.line.push_str(&escape(&text));
    }

    /// Breaks the line, or ends the paragraph where the line was just broken, since a
    /// mail often parts its paragraphs with two breaks.
    fn line_break(&mut self) {
        if let Some(line) = self.line.strip_suffix("<br>") {
            self.line.truncate(line.len());
            self.end("p");
        } else if self.visible {
            self.line.push_str("<br>");
        }
    }

    /// Ends the block being built, which becomes the element `tag` when a reader can
    /// see a part of it, and starts the next inside the same inline elements.
    fn end(&mut self, tag: &'static str) {
        if self.visible && self.blocks.len() == BLOCK_LIMIT {
            self.cut = true;
        } else if self.visible {
            let line = self.line.trim_end();
            let mut content = line
                .strip_suffix("<br>")
                .unwrap_or(line)
                .trim_end()
                .to_owned();
            for (inline, _) in self.open.iter().rev() {
                close(&mut content, inline);
            }
            self.lines += (self.bytes - self.finished).div_ceil(LINE_BYTES).max(1)
                + content.matches("<br>").count();
            self.blocks.push((tag, content));
            // A folded body parts its blocks with a blank line, which Telegram counts.
            self.bytes += 2;
        }
        self.finished = self.bytes;
        self.line = self
            .open
            .iter()
            .map(|(_, opening)| opening.as_str())
            .collect();
        self.visible = false;
    }

    /// The blocks, folded into an expandable quotation where they take more lines than a
    /// glance at the chat reads. Telegram Android folds a quotation only when it holds a
    /// single paragraph, so the folded blocks become one paragraph with a blank line
    /// between them, and a heading becomes a line in bold. The mark of a cut stays outside,
    /// where it shows while the quotation is folded.
    fn finish(mut self) -> String {
        self.end("p");
        let mut html: String = if self.lines > FOLD_LINES {
            let folded: Vec<String> = self
                .blocks
                .into_iter()
                .map(|(tag, content)| match tag {
                    "p" => content,
                    _ => format!("<b>{content}</b>"),
                })
                .collect();
            format!(
                "<blockquote expandable><p>{}</p></blockquote>\n",
                folded.join("<br><br>")
            )
        } else {
            let shown: Vec<String> = self
                .blocks
                .iter()
                .map(|(tag, content)| format!("<{tag}>{content}</{tag}>\n"))
                .collect();
            shown.concat()
        };
        if self.cut {
            html.push_str("<p><i>The rest of the mail is cut here.</i></p>\n");
        }
        html
    }
}

/// Whether a reader sees the character. A mail pads its layout with the others.
fn seen(c: char) -> bool {
    !c.is_whitespace()
        && !matches!(
            c,
            '\u{ad}' | '\u{34f}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}'
        )
}

fn close(html: &mut String, tag: &str) {
    html.push_str("</");
    html.push_str(tag);
    html.push('>');
}

#[cfg(test)]
mod tests {
    use super::{
        BLOCK_LIMIT, DEPTH_LIMIT, FOLD_LINES, HEAD_LIMIT, LINE_BYTES, PARSE_STEP, TEXT_LIMIT,
        render,
    };

    const CUT: &str = "<p><i>The rest of the mail is cut here.</i></p>\n";

    fn folded(paragraph: &str) -> String {
        format!("<blockquote expandable><p>{paragraph}</p></blockquote>\n")
    }

    fn fixture(name: &str) -> Vec<u8> {
        let path = format!("{}/tests/mails/{name}.eml", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&path).unwrap_or_else(|error| panic!("{path}: {error}"))
    }

    fn body(name: &str) -> String {
        render("gmx", &fixture(name)).body
    }

    fn body_of(text: &str) -> String {
        let raw = format!("Subject: A\r\nFrom: a@example.com\r\n\r\n{text}\r\n");
        render("gmx", raw.as_bytes()).body
    }

    fn body_of_html(html: &str) -> String {
        let raw = format!("Subject: A\r\nContent-Type: text/html\r\n\r\n{html}\r\n");
        render("gmx", raw.as_bytes()).body
    }

    #[test]
    fn a_plain_mail_shows_its_subject_its_sender_the_account_and_its_text() {
        let report = render("gmx", &fixture("plain"));
        assert_eq!(
            report.head,
            "<p><b>Lunch on Friday</b><br><b>From:</b> Alice Example &lt;alice@example.com&gt;<br><b>To:</b> someone@example.com #gmx</p>"
        );
        assert_eq!(
            report.body,
            "<p>Hi,</p>\n\
             <p>are you free on Friday at noon?</p>\n\
             <p>Alice</p>\n"
        );
    }

    #[test]
    fn encoded_headers_and_a_legacy_charset_are_decoded() {
        let report = render("gmx", &fixture("encoded"));
        assert_eq!(
            report.head,
            "<p><b>日本語の件名 🎉</b><br><b>From:</b> 山田 太郎 &lt;taro@example.jp&gt;<br><b>To:</b> #gmx</p>"
        );
        assert_eq!(
            report.body,
            "<p>こんにちは。<br>明日の会議は十時からです。</p>\n"
        );
    }

    #[test]
    fn the_html_of_a_mail_is_shown_in_place_of_the_text_beside_it() {
        assert_eq!(
            body("alternative"),
            "<p>Thanks for your order <b>#1234</b>.</p>\n"
        );
    }

    #[test]
    fn html_keeps_its_headings_its_formatting_and_its_links() {
        assert_eq!(
            body("html"),
            "<h1>Welcome</h1>\n\
             <p>Please <a href=\"https://example.com/confirm?token=abc\">confirm your address</a> \
             within <b>24 hours</b>.</p>\n"
        );
    }

    #[test]
    fn a_layout_of_tables_is_shown_as_paragraphs_with_its_links() {
        assert_eq!(
            body("table"),
            "<blockquote expandable><p>\
             <a href=\"https://example.com/account\">My account</a><br><br>\
             <b>This week</b><br><br>\
             Everything is <b>20 % off</b> until Sunday.<br><br>\
             No code needed.<br><br>\
             <a href=\"https://example.com/offers\">See the offers</a><br><br>\
             1. Pick<br><br>\
             2. Pay<br><br>\
             • Free returns<br><br>\
             You get this mail as a customer &amp; can \
             <a href=\"mailto:leave@example.com\">leave</a> or go up.</p></blockquote>\n"
        );
    }

    #[test]
    fn html_that_shows_nothing_gives_way_to_the_text_beside_it() {
        let raw = String::from_utf8(fixture("alternative")).expect("a fixture in UTF-8");
        let raw = raw.replace(
            "<p>Thanks for your order <b>#1234</b>.</p>",
            "<p>&nbsp;</p>",
        );
        assert_eq!(
            render("gmx", raw.as_bytes()).body,
            "<p>Thanks for your order #1234.</p>\n"
        );
    }

    #[test]
    fn an_attachment_is_named_in_the_head_and_left_out_of_the_body() {
        let report = render("gmx", &fixture("attachment"));
        assert_eq!(
            report.head,
            "<p><b>Report</b><br><b>From:</b> Bob &lt;bob@example.com&gt;<br><b>To:</b> #gmx<br>\
             <b>Attachments:</b> report.pdf</p>"
        );
        assert_eq!(report.body, "<p>The report is attached.</p>\n");
    }

    #[test]
    fn the_head_shows_the_recipients_where_replies_go_and_the_attachments() {
        let report = render("gmx", &fixture("headers"));
        assert_eq!(
            report.head,
            "<p><b>Your order has shipped</b><br>\
             <b>From:</b> Example Shop &lt;orders@example.com&gt;<br>\
             <b>To:</b> Me &lt;me@example.org&gt;, partner@example.net #gmx<br>\
             <b>Cc:</b> Team &lt;team@example.com&gt;<br>\
             <b>Reply-To:</b> support@example.com<br>\
             <b>Attachments:</b> invoice.pdf, scan.pdf, IMG_1.jpg, (unnamed)</p>"
        );
        assert_eq!(report.body, "<p>Your order is on its way.</p>\n");
    }

    #[test]
    fn replies_that_go_to_the_sender_are_not_shown() {
        let raw =
            "Subject: A\r\nFrom: Bob <bob@example.com>\r\nReply-To: BOB@example.com\r\n\r\nHi\r\n";
        assert_eq!(
            render("gmx", raw.as_bytes()).head,
            "<p><b>A</b><br><b>From:</b> Bob &lt;bob@example.com&gt;<br><b>To:</b> #gmx</p>"
        );
    }

    #[test]
    fn a_mail_without_subject_sender_or_text_still_shows_the_account() {
        for raw in [&fixture("bare")[..], b""] {
            let report = render("gmx", raw);
            assert_eq!(report.head, "<p><b>(no subject)</b><br><b>To:</b> #gmx</p>");
            assert_eq!(report.body, "");
        }
    }

    #[test]
    fn a_word_after_a_hash_in_a_mail_is_kept_from_becoming_a_hashtag_but_a_number_is_not() {
        let raw = "Subject: #work\r\nFrom: #bank <a@example.com>\r\nTo: #home <b@example.com>\r\n\
                   Content-Type: text/html\r\n\r\n<p>Join #work, #<b>news</b> and #2fa in #12</p>\r\n";
        let report = render("gmx", raw.as_bytes());
        assert_eq!(
            report.head,
            "<p><b>#\u{2060}work</b><br><b>From:</b> #\u{2060}bank &lt;a@example.com&gt;<br>\
             <b>To:</b> #\u{2060}home &lt;b@example.com&gt; #gmx</p>"
        );
        assert_eq!(
            report.body,
            "<p>Join #\u{2060}work, #\u{2060}<b>news</b> and #2fa in #12</p>\n"
        );
    }

    #[test]
    fn the_markup_in_a_text_is_shown_as_text() {
        assert_eq!(
            body_of("if a < b && b > c: \"<b>\""),
            "<p>if a &lt; b &amp;&amp; b &gt; c: &quot;&lt;b&gt;&quot;</p>\n"
        );
    }

    #[test]
    fn control_characters_are_dropped() {
        let raw = b"Subject: A\x07B\r\nFrom: a@example.com\r\n\r\none\x00two\x1b[0m\r\n";
        let report = render("gmx", raw);
        assert_eq!(
            report.head,
            "<p><b>AB</b><br><b>From:</b> a@example.com<br><b>To:</b> #gmx</p>"
        );
        assert_eq!(report.body, "<p>onetwo[0m</p>\n");
    }

    #[test]
    fn a_subject_of_control_characters_alone_counts_as_none() {
        let report = render("gmx", b"Subject: \x07\x08\r\nFrom: a@example.com\r\n\r\n");
        assert_eq!(
            report.head,
            "<p><b>(no subject)</b><br><b>From:</b> a@example.com<br><b>To:</b> #gmx</p>"
        );
    }

    #[test]
    fn a_link_telegram_cannot_follow_is_shown_as_its_text() {
        assert_eq!(
            body_of_html("<a href=\"javascript:alert(1)\">Click</a> or <a>stay</a>"),
            "<p>Click or stay</p>\n"
        );
    }

    #[test]
    fn elements_nested_beyond_the_limit_are_cut_and_marked() {
        let html = format!("<p>Before</p>{}Deep", "<div>".repeat(20_000));
        assert_eq!(body_of_html(&html), format!("<p>Before</p>\n{CUT}"));
    }

    #[test]
    fn elements_nested_within_the_limit_are_laid_out() {
        let html = format!("<p>Before</p>{}Deep", "<div>".repeat(DEPTH_LIMIT - 10));
        assert_eq!(body_of_html(&html), "<p>Before</p>\n<p>Deep</p>\n");
    }

    #[test]
    fn inline_elements_inside_their_own_tag_are_left_out() {
        let html = format!(
            "<p><a href=\"https://example.com/\">{}Deep</a></p>",
            "<b><i><u><strong>".repeat(10)
        );
        assert_eq!(
            body_of_html(&html),
            "<p><a href=\"https://example.com/\"><b><i><u>Deep</u></i></b></a></p>\n"
        );
    }

    #[test]
    fn html_parsed_in_several_steps_is_laid_out_whole() {
        let content = format!("{}<b>x</b>", "é".repeat(20));
        let paragraph = format!("<p>{content}</p>");
        assert!(paragraph.len() * 300 > PARSE_STEP * 4);
        assert_eq!(
            body_of_html(&paragraph.repeat(300)),
            folded(&vec![content; 300].join("<br><br>"))
        );
    }

    #[test]
    fn a_subject_and_a_sender_beyond_the_limit_are_cut_and_marked() {
        let long = "é".repeat(HEAD_LIMIT);
        let raw = format!("Subject: {long}\r\nFrom: {long} <a@example.com>\r\n\r\nHi\r\n");
        let cut = format!("{}…", "é".repeat(HEAD_LIMIT / 2));
        assert_eq!(
            render("gmx", raw.as_bytes()).head,
            format!("<p><b>{cut}</b><br><b>From:</b> {cut}<br><b>To:</b> #gmx</p>")
        );
    }

    #[test]
    fn a_list_of_recipients_beyond_the_limit_is_cut_and_marked() {
        let to: Vec<String> = (0..100).map(|n| format!("p{n}@example.com")).collect();
        let to = to.join(", ");
        let raw = format!("Subject: A\r\nTo: {to}\r\n\r\nHi\r\n");
        assert_eq!(
            render("gmx", raw.as_bytes()).head,
            format!("<p><b>A</b><br><b>To:</b> {}… #gmx</p>", &to[..HEAD_LIMIT])
        );
    }

    #[test]
    fn a_list_item_shows_its_mark_beside_its_first_block() {
        assert_eq!(
            body_of_html(
                "<ul><li><p>Free returns</p></li><li><div>Two</div><div>blocks</div></li>\
                 <li></li></ul><ol><li><b>One</b></li><li><p>Two</p></li></ol>"
            ),
            "<p>• Free returns</p>\n\
             <p>• Two</p>\n\
             <p>blocks</p>\n\
             <p>1. <b>One</b></p>\n\
             <p>2. Two</p>\n"
        );
    }

    #[test]
    fn preformatted_text_inside_other_elements_keeps_its_lines() {
        assert_eq!(
            body_of_html("<pre><code>fn main() {\n    run();\n}</code></pre><p>a\nb</p>"),
            "<p><code>fn main() {<br> run();<br>}</code></p>\n<p>a b</p>\n"
        );
    }

    #[test]
    fn a_subject_and_a_sender_cannot_turn_the_direction_of_the_head() {
        let raw =
            "Subject: Pay\u{202e}slip\u{2066}\r\nFrom: \u{202e}Bank <a@example.com>\r\n\r\nHi\r\n";
        assert_eq!(
            render("gmx", raw.as_bytes()).head,
            "<p><b>Payslip</b><br><b>From:</b> Bank &lt;a@example.com&gt;<br><b>To:</b> #gmx</p>"
        );
    }

    #[test]
    fn preformatted_text_keeps_its_lines() {
        assert_eq!(
            body_of_html("<pre>one\n  two</pre>"),
            "<p>one<br> two</p>\n"
        );
    }

    #[test]
    fn a_text_beyond_what_the_head_leaves_is_cut_and_marked() {
        let long = "é".repeat(HEAD_LIMIT);
        let listed: Vec<String> = (0..100).map(|n| format!("p{n}@example.com")).collect();
        let listed = listed.join(", ");
        let paragraph = "word ".repeat(14);
        for text in [
            "word ".repeat(TEXT_LIMIT / 5),
            format!("{paragraph}\r\n\r\n").repeat(BLOCK_LIMIT),
        ] {
            let raw = format!(
                "Subject: {long}\r\nFrom: {long} <a@example.com>\r\nTo: {listed}\r\n\
                 Cc: {listed}\r\nReply-To: {listed}\r\n\r\n{text}\r\n"
            );
            let report = render("gmx", raw.as_bytes());
            let body = report.body.strip_suffix(CUT).expect("the mark of a cut");
            let total = shown(&report.head).len() + shown(body).len();
            assert!(
                (TEXT_LIMIT * 98 / 100..=TEXT_LIMIT).contains(&total),
                "{total} bytes shown"
            );
        }
    }

    /// The text Telegram shows of rich message HTML, where the HTML puts a line break
    /// only between blocks.
    fn shown(html: &str) -> String {
        let mut text = String::new();
        let mut tag = false;
        for c in html.replace('\n', "").replace("<br>", "\n").chars() {
            match c {
                '<' => tag = true,
                '>' if tag => tag = false,
                _ if !tag => text.push(c),
                _ => {}
            }
        }
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    }

    #[test]
    fn the_blocks_beyond_the_limit_are_cut_and_marked() {
        let lines = vec!["line"; BLOCK_LIMIT].join("<br><br>");
        let body = body_of(&"line\r\n\r\n".repeat(BLOCK_LIMIT + 1));
        assert_eq!(body, folded(&lines) + CUT);
        let body = body_of(&"line\r\n\r\n".repeat(BLOCK_LIMIT));
        assert_eq!(body, folded(&lines));
    }

    #[test]
    fn a_body_of_a_few_lines_is_shown_unfolded() {
        let body = body_of_html(&"<p>line</p>".repeat(FOLD_LINES - 1));
        assert_eq!(body, "<p>line</p>\n".repeat(FOLD_LINES - 1));
        let body = body_of_html(&format!(
            "<h2>Title</h2>{}",
            "<p>line</p>".repeat(FOLD_LINES - 1)
        ));
        assert_eq!(
            body,
            format!("<h2>Title</h2>\n{}", "<p>line</p>\n".repeat(FOLD_LINES - 1))
        );
    }

    #[test]
    fn a_body_of_more_lines_is_folded_into_one_paragraph() {
        let body = body_of_html(&format!(
            "<h2>Title</h2>{}",
            "<p>line</p>".repeat(FOLD_LINES)
        ));
        let lines = ["line"; FOLD_LINES].join("<br><br>");
        assert_eq!(body, folded(&format!("<b>Title</b><br><br>{lines}")));
        let broken = ["line"; FOLD_LINES + 1].join("<br>");
        assert_eq!(body_of_html(&format!("<p>{broken}</p>")), folded(&broken));
    }

    #[test]
    fn a_long_paragraph_counts_the_lines_it_wraps_into() {
        let fits = "a".repeat(LINE_BYTES * FOLD_LINES);
        assert_eq!(body_of(&fits), format!("<p>{fits}</p>\n"));
        let wraps = "a".repeat(LINE_BYTES * FOLD_LINES + 1);
        assert_eq!(body_of(&wraps), folded(&wraps));
    }
}
