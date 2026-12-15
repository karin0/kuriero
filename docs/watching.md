# Watching an inbox

`watch` in `src/watch.rs` follows the inbox of one account and calls `deliver` with each
message that arrives. The process runs one `watch` per account on a single thread.

## The cursor

The only state of a watcher is its cursor, the UID of the newest message it handed on.
Whenever the server announces a change, and when a connection opens, the watcher
fetches every message above the cursor. It reads the inbox itself each time, and the
content of an announcement decides nothing, so a missed or repeated announcement costs
at most one extra fetch.

The cursor moves past a message once `deliver` returns for it. A `deliver` that returns
has therefore taken responsibility for the message, and one that cannot yet do so has to
wait and try again without returning.

The cursor is kept in memory. A watcher that starts without one begins at the newest
message of the inbox, so mail that arrives while the process is down is skipped. The
same happens when the server announces a new UIDVALIDITY, since the UIDs of the old
numbering identify no message of the new one.

## Failures

Every failure of a session ends its connection, and the watcher connects again after a
wait that doubles from one second to ten minutes. A rejected login is handled the same
way, since an account whose password was revoked must leave the other accounts watched,
and the ten minutes bound how often the server sees the rejected password.

Two timers bound how long a dead connection can go unnoticed. TCP keepalive probes end a
connection about two minutes after the path to the server is lost. Each `IDLE` ends
after 29 minutes and is followed by a fetch, which also covers a server that stopped
announcing over a live connection.
