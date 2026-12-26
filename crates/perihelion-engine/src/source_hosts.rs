//! What Settings say about the source hosts beside GitHub's own accounts: which are switched
//! off, and the sign-ins saved for the hosts that take a token.

use std::sync::Arc;

use perihelion_git::{
    BitbucketAccounts, BitbucketToken, HostTokens, PrHost, SourceHosts, set_source_hosts,
};

use crate::secrets::VarKind;
use crate::{Engine, EnvVar, Error, Result};

const SCOPE: &str = "bitbucket";

/// One thing Settings hold to sign in to a host. They are saved together, under the name
/// Bitbucket's were first saved by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInField {
    /// A Cloud access token.
    AccessToken,
    /// The Atlassian account of the API token.
    Email,
    ApiToken,
    /// The Data Center server's address.
    Server,
    ServerToken,
    GitCafeToken,
    TanStackToken,
}

impl SignInField {
    fn name(self) -> &'static str {
        match self {
            Self::AccessToken => "access_token",
            Self::Email => "email",
            Self::ApiToken => "api_token",
            Self::Server => "server",
            Self::ServerToken => "server_token",
            Self::GitCafeToken => "gitcafe_token",
            Self::TanStackToken => "tanstack_token",
        }
    }

    fn secret(self) -> bool {
        !matches!(self, Self::Email | Self::Server)
    }
}

/// A server address as it is saved: `https://` unless it says `http://`, no sign-in in it.
fn server_address(value: &str) -> Result<String> {
    let value = value.trim_end_matches('/');
    let url = match value.contains("://") {
        true => value.to_owned(),
        false => format!("https://{value}"),
    };
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    match rest {
        Some(rest)
            if !rest.is_empty()
                && !rest.starts_with('/')
                && !rest.contains(['@', '?', '#', ' ']) =>
        {
            Ok(url)
        }
        _ => Err(Error::Invalid(
            "Enter the server's address, such as https://bitbucket.example.com.".to_owned(),
        )),
    }
}

impl Engine {
    /// Which of the sign-in fields hold something.
    pub fn sign_in_saved(&self) -> Result<Vec<SignInField>> {
        let rows = self.settings()?.bitbucket;
        Ok([
            SignInField::AccessToken,
            SignInField::Email,
            SignInField::ApiToken,
            SignInField::Server,
            SignInField::ServerToken,
            SignInField::GitCafeToken,
            SignInField::TanStackToken,
        ]
        .into_iter()
        .filter(|field| rows.iter().any(|row| row.name == field.name()))
        .collect())
    }

    /// The saved value of a field that is not a secret; empty without one.
    pub fn sign_in_value(&self, field: SignInField) -> Result<String> {
        Ok(self
            .settings()?
            .bitbucket
            .into_iter()
            .find(|row| row.name == field.name() && !row.sensitive)
            .map(|row| row.value)
            .unwrap_or_default())
    }

    /// Saves each field given; an empty value removes what was saved. The tokens go to the
    /// secret store.
    ///
    /// # Errors
    /// When a value is not usable or cannot be saved. No message holds a token.
    pub fn set_sign_in(&self, values: &[(SignInField, String)]) -> Result<()> {
        {
            let _secrets = self.secrets_write();
            let old = self.settings()?.bitbucket;
            let mut rows: Vec<EnvVar> = old
                .iter()
                .filter(|row| values.iter().all(|(field, _)| field.name() != row.name))
                .map(|row| EnvVar {
                    value: if row.sensitive {
                        String::new()
                    } else {
                        row.value.clone()
                    },
                    keep_saved: row.sensitive,
                    ..row.clone()
                })
                .collect();
            for (field, value) in values {
                let value = value.trim();
                if value.is_empty() {
                    continue;
                }
                if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err(Error::Invalid(
                        "A token, email or address holds no spaces.".to_owned(),
                    ));
                }
                let value = match field {
                    SignInField::Server => server_address(value)?,
                    _ => value.to_owned(),
                };
                rows.push(EnvVar {
                    name: field.name().to_owned(),
                    value,
                    sensitive: field.secret(),
                    ..EnvVar::default()
                });
            }
            let rows = self.store_vars(SCOPE, VarKind::Env, &old, rows)?;
            match self.update_settings(|s| s.bitbucket = rows.clone()) {
                Ok(_) => self.drop_secrets(SCOPE, &old, &rows),
                Err(error) => {
                    self.drop_secrets(SCOPE, &rows, &old);
                    return Err(error);
                }
            }
            self.forget_old_plain_text(&rows);
        }
        Ok(())
    }

    fn sign_in_secret(&self, field: SignInField) -> Result<String> {
        let rows: Vec<EnvVar> = self
            .settings()?
            .bitbucket
            .into_iter()
            .filter(|row| row.name == field.name())
            .collect();
        Ok(self
            .load_vars(SCOPE, &rows)?
            .pop()
            .map(|(_, value)| value)
            .unwrap_or_default())
    }

    /// Hands the choices to the calls `perihelion-git` makes, and forgets the sign-ins found
    /// so far. Only the app itself calls it: from then on `fj` and `gt` are asked who they are
    /// signed in to.
    pub fn apply_source_hosts(&self) {
        let settings = match self.settings() {
            Ok(settings) => settings,
            Err(error) => {
                log::warn!("reading the source host settings failed: {error}");
                return;
            }
        };
        let plain = |field: SignInField| {
            settings
                .bitbucket
                .iter()
                .find(|row| row.name == field.name() && !row.sensitive)
                .map(|row| row.value.clone())
                .unwrap_or_default()
        };
        let engine = self.clone();
        let tokens = self.clone();
        set_source_hosts(Some(SourceHosts {
            off: settings.source_hosts_off.clone(),
            bitbucket: BitbucketAccounts {
                server: plain(SignInField::Server),
                email: plain(SignInField::Email),
                // Read when a call needs it, so starting up asks the keychain for nothing.
                read_token: Some(Arc::new(move |token| {
                    let field = match token {
                        BitbucketToken::Access => SignInField::AccessToken,
                        BitbucketToken::Api => SignInField::ApiToken,
                        BitbucketToken::Server => SignInField::ServerToken,
                    };
                    engine
                        .sign_in_secret(field)
                        .map_err(|error| error.to_string())
                })),
                cloud_api: String::new(),
            },
            tokens: HostTokens {
                read: Some(Arc::new(move |host| {
                    let field = match host {
                        PrHost::GitCafe => SignInField::GitCafeToken,
                        PrHost::TanStackSource => SignInField::TanStackToken,
                        _ => return Ok(String::new()),
                    };
                    tokens
                        .sign_in_secret(field)
                        .map_err(|error| error.to_string())
                })),
                apis: Vec::new(),
            },
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitbuckets_tokens_go_to_the_secret_store_and_an_empty_one_removes() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine
            .set_sign_in(&[
                (SignInField::Server, "code.example/bitbucket/".into()),
                (SignInField::ServerToken, "sekret".into()),
            ])
            .unwrap();
        let saved = serde_json::to_string(&engine.settings().unwrap()).unwrap();
        assert!(!saved.contains("sekret"), "{saved}");
        assert_eq!(
            engine.sign_in_value(SignInField::Server).unwrap(),
            "https://code.example/bitbucket"
        );
        assert_eq!(
            engine.sign_in_secret(SignInField::ServerToken).unwrap(),
            "sekret"
        );
        // Saving another field keeps the token.
        engine
            .set_sign_in(&[(SignInField::Email, "a@example.com".into())])
            .unwrap();
        assert_eq!(
            engine.sign_in_secret(SignInField::ServerToken).unwrap(),
            "sekret"
        );
        engine
            .set_sign_in(&[(SignInField::ServerToken, String::new())])
            .unwrap();
        assert!(
            !engine
                .sign_in_saved()
                .unwrap()
                .contains(&SignInField::ServerToken)
        );
        // The other hosts' tokens are kept the same way, and saving one keeps the rest.
        engine
            .set_sign_in(&[(SignInField::GitCafeToken, "cafe-sekret".into())])
            .unwrap();
        let saved = serde_json::to_string(&engine.settings().unwrap()).unwrap();
        assert!(!saved.contains("cafe-sekret"), "{saved}");
        assert_eq!(
            engine.sign_in_secret(SignInField::GitCafeToken).unwrap(),
            "cafe-sekret"
        );
        engine
            .set_sign_in(&[(SignInField::TanStackToken, "src-sekret".into())])
            .unwrap();
        let saved = serde_json::to_string(&engine.settings().unwrap()).unwrap();
        assert!(!saved.contains("src-sekret"), "{saved}");
        assert_eq!(
            engine.sign_in_secret(SignInField::TanStackToken).unwrap(),
            "src-sekret"
        );
        assert!(
            engine
                .set_sign_in(&[(SignInField::Server, "https://me:pw@host".into())])
                .is_err()
        );
    }
}
