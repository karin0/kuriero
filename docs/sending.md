# Sending a mail

`main` in `src/main.rs` gives each watcher a `deliver` that lays the mail out with
`render` and sends the report with `telegram::send`, and a `record` that writes each
cursor of the watcher to the state file.

## When a mail counts as sent

`telegram::send` returns only after Telegram has taken a message for the mail, and it
repeats a failed call for as long as it takes. The watcher records the cursor after
`deliver` returns. A mail is therefore sent at least once: mail waits while Telegram is
unreachable, and a process stopped between the sending and the recording sends the mail
again when it starts.

Telegram parses a report, so it can refuse one for what the mail contains. An answer of
4xx other than 429 counts as such a refusal, and `telegram::send` sends a notice in
place of the report, with the head of the report and the reason Telegram gave, so that
one mail cannot hold back the mail after it. `render` cuts each field of the head to a
length Telegram takes, so a notice that Telegram refuses as well leaves the chat as
the cause, such as a chat the bot cannot write to. The mail then waits like any other
failed call, and each attempt logs a warning.

`main` catches a panic of `render`, logs an error and sends a message that tells of a
mail Kuriero failed to lay out. A process that the panic ended would meet the same mail
each time it started, since the cursor is still before it, and would send no mail of any
account. `render` keeps no state, so a panic leaves none behind. A stack overflow and an
abort end the process all the same.

A state file that cannot be written is logged as an error and the process goes on, since
stopping would send the same mail again at every restart.

## Layout

A mail is reported as one rich message, sent with `sendRichMessage`. One message for
each mail keeps two mails that arrive together apart in the chat without a lock around
the sending, so a mail that waits for Telegram holds back only the mail of its own
account. The message opens with a head of the subject and the fields of the mail a reader
decides by, and a body beyond what one message holds is cut and marked.

The account is a hashtag, since Telegram lists every message with the hashtag when it is
tapped, which sorts one chat by account. It closes the line of the recipients, which
every mail shows even without recipients, since the recipients often name someone other
than the account, as for a mailing list or a blind copy. Telegram takes a word after `#`
anywhere in a message for a hashtag, which would list a mail that writes `#` and the name
of another account under that account, so a word joiner follows each `#` of the mail,
which Telegram did not take for a hashtag, measured on 2026-12-16. A `#` before a digit
keeps its number as written, such as an order number, since an account name starts with
a letter. The names of the
attachments come from the part of the mail that the watcher fetched, so a mail beyond
that part can name only some of them.

A body that takes more than a few lines on a phone is folded into an expandable
quotation, which shows its first lines until it is tapped, so a long mail does not push
the mail before it out of view. Telegram Android folded such a quotation only when it held
a single paragraph, measured on 2026-12-16, so a folded body is one paragraph in which a
blank line parts the blocks and a heading is a line in bold. A shorter body keeps its
blocks, since Android folds a quotation of three lines as well.

The body is the HTML of a mail that has one, and its text otherwise, since the text
beside an HTML part is often a placeholder: among the six largest of eleven mails
measured on 2026-12-16, one of 148 KB carried a text of 39 bytes.

Telegram cannot be given the HTML of a mail as it is. In the same measurement it took
the HTML of ten mails without an error, but of those laid out with nested tables it
showed a fraction of the text and at most five of 27 to 49 links, it fetched and showed
their remote images, and it refused one mail for an image. `render` therefore reduces
the HTML to what a rich message showed in full for all eleven: paragraphs, headings,
inline formatting and links. Every other element that starts a line of its own, a table
cell included, becomes a paragraph, and images, styles and scripts are dropped. `render`
does not read the CSS of a mail, so text that a mail hides with CSS is shown.

`render` gives the HTML to the parser in steps and ends the parsing where the elements
nest deeper than a limit, and the body is cut and marked there. html5ever takes time that
grows with the square of the depth, measured at 47 s for the nesting that fits into one
mail, and the watchers of all accounts wait while it parses.
