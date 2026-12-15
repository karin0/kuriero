# Watching an inbox

`watch` in `src/watch.rs` follows the inbox of one account and calls `deliver` with each
message that arrives. The process runs one `watch` per account on a single thread.

## The cursor

The only state of a watcher is its cursor, the UID of the newest message it handed on
together with the UIDVALIDITY the server announced for the inbox. Whenever the server
announces a change, and when a connection opens, the watcher lists every message above
the cursor and reads them one by one. It reads the inbox itself each time, and the
content of an announcement decides nothing, so a missed or repeated announcement costs
at most one extra listing.

The cursor moves past a message once `deliver` returns for it. A `deliver` that returns
has therefore taken responsibility for the message, and one that cannot yet do so has to
wait and try again without returning. The watcher calls `record` with each cursor it
moves to, and the caller keeps the last one across restarts and passes it to the next
`watch`.

A watcher that starts without a cursor begins after the newest message of the inbox. It
does the same when the server announces another UIDVALIDITY than the cursor has, since
the UIDs of the old numbering identify no message of the new one, so the mail that
arrived meanwhile is skipped. It records the cursor it begins from before any mail
arrives, so that a restart continues from there and hands on the mail that arrived
while the process was down.

The watcher reads the first mebibyte of a message. The text of a message precedes its
attachments, so the limit keeps the time and the memory of one message bounded without
cutting what is shown. The server sends these bytes as one answer, which has five minutes
to arrive where every other answer has one, so that a slow link carries a whole message.

## Failures

Every failure of a session ends its connection, and the watcher connects again after a
wait that doubles from one second to ten minutes. A rejected login is handled the same
way, since an account whose password was revoked must leave the other accounts watched,
and the ten minutes bound how often the server sees the rejected password.

Two timers bound how long a dead connection can go unnoticed. TCP keepalive probes end a
connection about two minutes after the path to the server is lost. Each `IDLE` ends
after 29 minutes and is followed by a fetch, which also covers a server that stopped
announcing over a live connection.
