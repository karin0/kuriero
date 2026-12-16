# Kuriero

Kuriero watches the inboxes of IMAP accounts and sends each mail that arrives to a
Telegram chat. Kuriero is Esperanto for courier.

It keeps one connection to each account open and waits in the IMAP `IDLE` command, so the
server announces a mail as it arrives. A mail becomes one Telegram rich message that
opens with its subject in bold. Below it come the sender, the recipients followed by the
name of the account as a hashtag, which lists every mail of the account when tapped, the
address replies go to where it differs from the sender, and the names of the
attachments, followed by the text of the mail, which is folded to its first lines when
it is long and opens when tapped. An HTML mail keeps its headings, its bold and italic
text and its links, and its layout becomes paragraphs. Images and attachments
are left out of the text, and a text longer than one message holds is cut there.

Kuriero opens each inbox read-only and leaves every mail as it found it. It remembers
the last mail it sent from each account in `$XDG_STATE_HOME/kuriero/state.toml`, or
`~/.local/state/kuriero/state.toml` when that variable is unset. After a failed
connection or a restart it sends the mail that arrived in between. An account seen for
the first time starts with the next mail to arrive, and so does an account whose `host`
or `user` has changed.

Telegram can receive a mail twice when Kuriero is stopped while sending it. While
Telegram cannot be reached, mail waits and is sent once it can. Where Telegram refuses
the text of a mail, Kuriero sends its subject and its sender with the reason Telegram
gave. A mail that Kuriero itself fails to lay out is reported as `(unreadable mail)`.

## Configuration

`$XDG_CONFIG_HOME/kuriero/config.toml`, or `~/.config/kuriero/config.toml` when that
variable is unset, names the chat and lists the accounts:

```toml
chat = 123456789

[[accounts]]
name = 'personal'
host = 'imap.example.com'
user = 'someone@example.com'
```

`chat` is the id of the Telegram chat that receives the mail. The bot has to be able to
write there, so for a private chat its owner first sends the bot `/start`. The bot's
token is read from the environment variable `KURIERO_BOT_TOKEN`. Use a bot that no
other program runs.

`api_base = 'http://localhost:8081'` above `[[accounts]]` sends the messages through a
[local Bot API server](https://core.telegram.org/bots/api#using-a-local-bot-api-server)
at that address. The server has to implement Bot API 10.5 or later, which lets a
folded quotation of a rich message hold paragraphs. Telegram requires the bot to be logged out of the official server first,
with the `logOut` method. Without the key, Kuriero uses the official server.

`name` is what the messages and the log call the account. It consists of `a-z`, `0-9`
and `_` and starts with a letter, since its hashtag must differ from a number such as
`#1234` in a mail, and the password of the account is read from the environment variable
`KURIERO_PASSWORD_` followed by the name in upper case, `KURIERO_PASSWORD_PERSONAL` here.
`host` is the IMAP server, which has to accept TLS connections on port 993, the `LOGIN`
command and `IDLE`. Some providers require IMAP access to be switched on in the account
settings, or a separate app password, before such a login succeeds.

`RUST_LOG` filters the log as [krr-logger](https://github.com/karin0/krr-logger)
describes. Keep the `async_imap` target above the `trace` level, since at that level it
logs every command sent to the server, including the login command with the password.

## Building

`cargo build --release` writes the binary to `target/release/kuriero`. It takes no
arguments.
