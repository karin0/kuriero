//! The chat and the accounts to watch, listed in `$XDG_CONFIG_HOME/kuriero/config.toml`,
//! and the bot's token and the password of each account, read from the environment.

use std::env;

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The Telegram chat the mail is sent to.
    pub chat: i64,
    /// The Bot API server.
    #[serde(default = "official")]
    pub api_base: String,
    pub accounts: Vec<Account>,
    #[serde(skip)]
    pub token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// Tells the accounts apart in the log and in the chat, where it tags each message as
    /// a hashtag, and names the variable of its password.
    pub name: String,
    /// The IMAP server, reached over TLS on port 993.
    pub host: String,
    pub user: String,
    #[serde(skip)]
    pub password: String,
}

fn official() -> String {
    "https://api.telegram.org".to_owned()
}

/// The variable an account's password is read from.
fn password_variable(name: &str) -> String {
    format!("KURIERO_PASSWORD_{}", name.to_ascii_uppercase())
}

const TOKEN_VARIABLE: &str = "KURIERO_BOT_TOKEN";

fn parse(text: &str, variable: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
    let mut config: Config = toml::from_str(text).map_err(|error| error.to_string())?;
    config.token = variable(TOKEN_VARIABLE).ok_or(format!("{TOKEN_VARIABLE} is not set"))?;
    if config.accounts.is_empty() {
        return Err("no account is listed".to_owned());
    }
    for index in 0..config.accounts.len() {
        let name = &config.accounts[index].name;
        // The name tags each message as a hashtag, and a mail can show a number after `#`
        // as it is written only because no name starts with a digit.
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
        if !name.chars().all(plain) || !name.starts_with(|c: char| c.is_ascii_lowercase()) {
            return Err(format!(
                "account name {name:?} needs to start with a letter a-z and may add only 0-9 and _"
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

pub fn load() -> Config {
    let path = crate::xdg_home("XDG_CONFIG_HOME", ".config").join("kuriero/config.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    parse(&text, |key| env::var(key).ok())
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::parse;

    const TWO: &str = "
        chat = 42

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
        assert_eq!(config.chat, 42);
        assert_eq!(config.token, "secret of KURIERO_BOT_TOKEN");
    }

    #[test]
    fn the_official_server_is_used_unless_another_is_given() {
        let config = parse(TWO, |_| Some(String::new())).expect("a valid file");
        assert_eq!(config.api_base, "https://api.telegram.org");
        let text = format!("api_base = 'http://localhost:8081'\n{TWO}");
        let config = parse(&text, |_| Some(String::new())).expect("a valid file");
        assert_eq!(config.api_base, "http://localhost:8081");
    }

    #[test]
    fn a_missing_password_is_reported_by_its_variable() {
        let message = error(TWO, |key| {
            (key != "KURIERO_PASSWORD_WORK_2").then(String::new)
        });
        assert_eq!(message, "KURIERO_PASSWORD_WORK_2 is not set");
    }

    #[test]
    fn a_missing_token_is_reported_by_its_variable() {
        let message = error(TWO, |key| (key != "KURIERO_BOT_TOKEN").then(String::new));
        assert_eq!(message, "KURIERO_BOT_TOKEN is not set");
    }

    #[test]
    fn a_name_that_cannot_name_a_variable_is_rejected() {
        let text = TWO.replace("'gmx'", "'my-gmx'");
        assert!(error(&text, |_| Some(String::new())).contains("\"my-gmx\""));
    }

    #[test]
    fn a_name_that_does_not_start_with_a_letter_is_rejected() {
        for name in ["", "2", "_", "2fa"] {
            let text = TWO.replace("'gmx'", &format!("'{name}'"));
            assert!(error(&text, |_| Some(String::new())).contains(&format!("{name:?}")));
        }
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
            error("chat = 42\naccounts = []", |_| Some(String::new())),
            "no account is listed"
        );
    }

    #[test]
    fn an_unknown_key_is_rejected() {
        let text = format!("{TWO}\nport = 143");
        assert!(error(&text, |_| Some(String::new())).contains("port"));
    }
}
