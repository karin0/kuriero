//! The cursor of each account, kept in `$XDG_STATE_HOME/kuriero/state.toml` so that a
//! restarted process continues where the last one stopped.
//!
//! A cursor is kept with the host and the user of its inbox and given only to an account
//! that still has both. The UIDVALIDITY of a cursor tells apart the numberings of one
//! inbox, and two inboxes can announce the same.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::Account;
use crate::watch::Cursor;

pub struct State {
    path: PathBuf,
    /// The cursors by account name, including those of accounts the settings no longer
    /// list.
    cursors: BTreeMap<String, Kept>,
}

/// A cursor and the inbox it counts in.
#[derive(Serialize, Deserialize)]
struct Kept {
    host: String,
    user: String,
    #[serde(flatten)]
    cursor: Cursor,
}

impl State {
    pub fn load() -> Self {
        let home = crate::xdg_home("XDG_STATE_HOME", ".local/state");
        let path = home.join("kuriero/state.toml");
        Self::open(path.clone()).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    fn open(path: PathBuf) -> io::Result<Self> {
        let cursors = match fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).map_err(io::Error::other)?,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error),
        };
        Ok(Self { path, cursors })
    }

    pub fn cursor(&self, account: &Account) -> Option<Cursor> {
        self.cursors
            .get(&account.name)
            .filter(|kept| kept.host == account.host && kept.user == account.user)
            .map(|kept| kept.cursor)
    }

    /// Records the cursor of an account and writes the file anew.
    pub fn record(&mut self, account: &Account, cursor: Cursor) -> io::Result<()> {
        let kept = Kept {
            host: account.host.clone(),
            user: account.user.clone(),
            cursor,
        };
        self.cursors.insert(account.name.clone(), kept);
        let text = toml::to_string(&self.cursors).map_err(io::Error::other)?;
        if let Some(directory) = self.path.parent() {
            fs::create_dir_all(directory)?;
        }
        // A rename replaces the file in one step, so a crash leaves the old or the new
        // cursors and never a part of either.
        let written = self.path.with_extension("toml.new");
        let mut file = File::create(&written)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&written, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::State;
    use crate::config::Account;
    use crate::watch::Cursor;

    fn account(name: &str, user: &str) -> Account {
        Account {
            name: name.to_owned(),
            host: "imap.example.com".to_owned(),
            user: user.to_owned(),
            password: String::new(),
        }
    }

    const FIRST: Cursor = Cursor {
        validity: 7,
        uid: 11,
    };
    const SECOND: Cursor = Cursor {
        validity: 9,
        uid: 3,
    };

    #[test]
    fn a_recorded_cursor_is_read_by_the_next_process() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("kuriero/state.toml");
        let (gmx, work) = (account("gmx", "someone"), account("work", "someone"));
        let mut state = State::open(path.clone()).expect("a state without a file");
        assert_eq!(state.cursor(&gmx), None);
        state.record(&gmx, FIRST).expect("a written file");
        state.record(&work, SECOND).expect("a written file");
        state.record(&gmx, SECOND).expect("a written file");

        let state = State::open(path).expect("the written file");
        assert_eq!(state.cursor(&gmx), Some(SECOND));
        assert_eq!(state.cursor(&work), Some(SECOND));
    }

    #[test]
    fn a_cursor_is_kept_from_another_inbox_under_the_same_name() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("state.toml");
        let mut state = State::open(path.clone()).expect("a state without a file");
        state
            .record(&account("gmx", "someone"), FIRST)
            .expect("a written file");

        let mut state = State::open(path).expect("the written file");
        let another_user = account("gmx", "another");
        let another_host = Account {
            host: "imap.example.org".to_owned(),
            ..account("gmx", "someone")
        };
        assert_eq!(state.cursor(&another_user), None);
        assert_eq!(state.cursor(&another_host), None);
        state.record(&another_user, SECOND).expect("a written file");
        assert_eq!(state.cursor(&another_user), Some(SECOND));
        assert_eq!(state.cursor(&account("gmx", "someone")), None);
    }

    #[test]
    fn the_cursor_of_an_account_the_process_did_not_touch_is_kept() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("state.toml");
        let (gmx, work) = (account("gmx", "someone"), account("work", "someone"));
        let mut state = State::open(path.clone()).expect("a state without a file");
        state.record(&gmx, FIRST).expect("a written file");

        let mut state = State::open(path.clone()).expect("the written file");
        state.record(&work, SECOND).expect("a written file");
        let state = State::open(path).expect("the written file");
        assert_eq!(state.cursor(&gmx), Some(FIRST));
    }

    #[test]
    fn a_file_that_does_not_read_as_cursors_is_refused() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("state.toml");
        std::fs::write(&path, "[gmx]\nuid = 'eleven'\n").expect("a written file");
        assert!(State::open(path).is_err());
    }
}
