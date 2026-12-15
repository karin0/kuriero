# Kuriero

Kuriero watches the inboxes of IMAP accounts and logs each message that arrives, with
the number of seconds between the server receiving the message and Kuriero seeing it.
Kuriero is Esperanto for courier.

It keeps one connection to each account open and waits in the IMAP `IDLE` command, so the
server announces a message as it arrives. When a connection fails, Kuriero connects
again and also logs the messages that arrived in between. It opens each inbox read-only
and leaves every message as it found it.

## Configuration

`$XDG_CONFIG_HOME/kuriero/config.toml`, or `~/.config/kuriero/config.toml` when that
variable is unset, lists the accounts:

```toml
[[accounts]]
name = 'personal'
host = 'imap.example.com'
user = 'someone@example.com'
```

`name` is what the log calls the account. It consists of `a-z`, `0-9` and `_`, and the
password of the account is read from the environment variable `KURIERO_PASSWORD_` followed
by the name in upper case, `KURIERO_PASSWORD_PERSONAL` here. `host` is the IMAP server,
which has to accept TLS connections on port 993, the `LOGIN` command and `IDLE`. Some
providers require IMAP access to be switched on in the account settings, or a separate
app password, before such a login succeeds.

`RUST_LOG` filters the log as [krr-logger](https://github.com/karin0/krr-logger)
describes. Keep the `async_imap` target above the `trace` level, since at that level it
logs every command sent to the server, including the login command with the password.

## Building

`cargo build --release` writes the binary to `target/release/kuriero`. It takes no
arguments.
