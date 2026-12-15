# Sending a mail

`main` in `src/main.rs` gives each watcher a `deliver` that lays the mail out with
`render` and sends the texts with `telegram::send`, and a `record` that writes each
cursor of the watcher to the state file.

## When a mail counts as sent

`telegram::send` returns only after Telegram has taken every text of the mail, and it
repeats a failed call for as long as it takes, whatever the failure. The watcher
records the cursor after `deliver` returns. A mail is therefore sent at least once: mail waits while
Telegram is unreachable, and a process stopped between the first text and the recording
sends the mail again when it starts.

A call that Telegram refuses for good, such as a chat the bot cannot write to, holds
the mail of its account back until the cause is removed, and each attempt logs a
warning. The alternative, skipping the mail after some attempts, loses mail without a
trace in the chat.

A state file that cannot be written is logged as an error and the process goes on, since
stopping would send the same mail again at every restart.

## Layout

The texts are plain text with one entity, the bold subject, and `render` builds them so
that Telegram has no reason to refuse one: each holds at most 4096 code points, none is
empty, and control characters are dropped. Markup that Telegram parses, such as HTML or
a rich message, could be refused for what a mail contains.

A mail with a text part shows that part, and the HTML part is converted only when the
mail has no other. Links of a converted part are numbered in the text and their targets
listed below it, since a confirmation link is often the reason a mail is read.

The texts of one mail are sent under a lock, so that mails of two accounts that arrive
together stay apart in the chat.
