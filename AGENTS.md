# Kuriero

The documents under `docs/` record the behavior and design of the code each one covers:

- [docs/watching.md](docs/watching.md): how an inbox is followed and what is guaranteed
  about the mail handed on, in `src/watch.rs` and `src/net.rs`.
- [docs/sending.md](docs/sending.md): how a mail becomes a Telegram message and when it
  counts as sent, in `src/render.rs`, `src/telegram.rs`, `src/state.rs` and
  `src/main.rs`.

## Checks

`./check.sh` runs every check.

The tests of `src/watch.rs` run the watcher against a server that each test scripts line
by line over an in-memory connection, on a paused clock. A test reads the commands the
watcher sends with `Server::expect`, which fails on any other command, so a script also
asserts the order of the commands. A wait in a script advances the clock, which makes
the retry waits and the timeouts exact durations a test can assert.

The tests of `src/render.rs` lay out the mails under `tests/mails/`, one file for each
shape of mail. The tests of `src/telegram.rs` send through a closure in place of the Bot
API, or to a server the test runs on the loopback interface, so no test reaches the
network.
