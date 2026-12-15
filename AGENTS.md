# Kuriero

The documents under `docs/` record the behavior and design of the code each one covers:

- [docs/watching.md](docs/watching.md): how an inbox is followed and what is guaranteed
  about the messages handed on, in `src/watch.rs` and `src/net.rs`.

## Checks

`./check.sh` runs every check.

The tests of `src/watch.rs` run the watcher against a server that each test scripts line
by line over an in-memory connection, on a paused clock. A test reads the commands the
watcher sends with `Server::expect`, which fails on any other command, so a script also
asserts the order of the commands. A wait in a script advances the clock, which makes
the retry waits and the timeouts exact durations a test can assert.
