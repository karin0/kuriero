//! The accounts to watch, listed in `$XDG_CONFIG_HOME/kuriero/config.toml`, and the
//! password of each, read from the environment.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub accounts: Vec<Account>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// Tells the accounts apart in the log, and names the variable of its password.
    pub name: String,
    /// The IMAP server, reached over TLS on port 993.
    pub host: String,
    pub user: String,
    #[serde(skip)]
    pub password: String,
}

/// The variable an account's password is read from.
fn password_variable(name: &str) -> String {
    format!("KURIERO_PASSWORD_{}", name.to_ascii_uppercase())
}

fn parse(text: &str, variable: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
    let mut config: Config = toml::from_str(text).map_err(|error| error.to_string())?;
    if config.accounts.is_empty() {
        return Err("no account is listed".to_owned());
    }
    for index in 0..config.accounts.len() {
        let name = &config.accounts[index].name;
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
        if name.is_empty() || !name.chars().all(plain) {
            return Err(format!(
                "account name {name:?} has characters other than a-z, 0-9 and _"
            ));
        }
        if config.accounts[..index]
            .iter()
            .any(|other| other.name == *name)
        {
            return Err(format!("account {name} is listed twice"));
        }
        let key = password_variable(name);
        config.accounts[index].password = variable(&key).ok_or(format!("{key} is not set"))?;
    }
    Ok(config)
}

/// The directory an XDG variable gives, which is one only when its path is absolute.
fn absolute(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

pub fn load() -> Config {
    let home = absolute(env::var_os("XDG_CONFIG_HOME"))
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").expect("HOME")).join(".config"));
    let path = home.join("kuriero/config.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    parse(&text, |key| env::var(key).ok())
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{absolute, parse};

    const TWO: &str = "
        [[accounts]]
        name = 'gmx'
        host = 'imap.example.com'
        user = 'someone@example.com'

        [[accounts]]
        name = 'work_2'
        host = 'imap.example.org'
        user = 'someone'
    ";

    fn error(text: &str, variable: impl Fn(&str) -> Option<String>) -> String {
        parse(text, variable).err().expect("a rejected file")
    }

    #[test]
    fn each_account_reads_the_password_of_its_name() {
        let config = parse(TWO, |key| Some(format!("secret of {key}"))).expect("a valid file");
        let passwords: Vec<&str> = config
            .accounts
            .iter()
            .map(|account| account.password.as_str())
            .collect();
        assert_eq!(
            passwords,
            [
                "secret of KURIERO_PASSWORD_GMX",
                "secret of KURIERO_PASSWORD_WORK_2"
            ]
        );
        assert_eq!(config.accounts[1].host, "imap.example.org");
    }

    #[test]
    fn a_missing_password_is_reported_by_its_variable() {
        let message = error(TWO, |key| (key == "KURIERO_PASSWORD_GMX").then(String::new));
        assert_eq!(message, "KURIERO_PASSWORD_WORK_2 is not set");
    }

    #[test]
    fn a_name_that_cannot_name_a_variable_is_rejected() {
        let text = TWO.replace("'gmx'", "'my-gmx'");
        assert!(error(&text, |_| Some(String::new())).contains("\"my-gmx\""));
    }

    #[test]
    fn a_name_listed_twice_is_rejected() {
        let text = TWO.replace("'work_2'", "'gmx'");
        assert_eq!(
            error(&text, |_| Some(String::new())),
            "account gmx is listed twice"
        );
    }

    #[test]
    fn a_file_without_an_account_is_rejected() {
        assert_eq!(
            error("accounts = []", |_| Some(String::new())),
            "no account is listed"
        );
    }

    #[test]
    fn an_unknown_key_is_rejected() {
        let text = format!("{TWO}\nport = 143");
        assert!(error(&text, |_| Some(String::new())).contains("port"));
    }

    #[test]
    fn an_xdg_variable_gives_a_directory_only_by_an_absolute_path() {
        assert_eq!(
            absolute(Some("/var/state".into())),
            Some(PathBuf::from("/var/state"))
        );
        assert_eq!(absolute(Some("state".into())), None);
        assert_eq!(absolute(Some("".into())), None);
        assert_eq!(absolute(None), None);
    }
}
