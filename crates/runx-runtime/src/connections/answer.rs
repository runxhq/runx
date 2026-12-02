//! A provider's token answer, kept as the provider gave it: the access
//! token, the refresh token when there is one, the expiry in whatever form
//! the provider says it, the scopes it granted, and any value it adds that
//! later requests need. Its `Debug` shows none of it.

use serde_json::{Map, Value};

use crate::time::millis_of;

/// A provider's token answer.
#[derive(Clone, PartialEq)]
pub struct Tokens(Map<String, Value>);

impl std::fmt::Debug for Tokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Tokens").finish_non_exhaustive()
    }
}

impl Tokens {
    /// The answer a token endpoint gave, which names an access token.
    ///
    /// # Errors
    ///
    /// Returns why it isn't a token answer.
    pub fn from_answer(answer: Value) -> Result<Self, String> {
        let Value::Object(answer) = answer else {
            return Err("the token answer isn't a JSON object".to_owned());
        };
        if !answer
            .get("access_token")
            .and_then(Value::as_str)
            .is_some_and(|token| !token.is_empty())
        {
            return Err("the token answer names no access token".to_owned());
        }
        Ok(Self(answer))
    }

    /// Tokens as this home sealed them.
    pub(super) fn parse(text: &str) -> Result<Self, String> {
        Self::from_answer(serde_json::from_str(text).map_err(|error| error.to_string())?)
    }

    pub(super) fn to_kept(&self) -> String {
        Value::Object(self.0.clone()).to_string()
    }

    #[must_use]
    pub fn access_token(&self) -> &str {
        self.0
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    #[must_use]
    pub fn refresh_token(&self) -> Option<&str> {
        self.0
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
    }

    /// This answer, carrying `before`'s refresh token when it gave none: a
    /// provider that doesn't rotate keeps the one it gave first.
    #[must_use]
    pub fn carrying(mut self, before: &Self) -> Self {
        if self.refresh_token().is_none()
            && let Some(token) = before.refresh_token()
        {
            self.0
                .insert("refresh_token".to_owned(), Value::String(token.to_owned()));
        }
        self
    }

    /// When the access token ends, given that the answer arrived at `now`:
    /// from seconds (`expires_in`, a number or a number in a string), or a
    /// time (`expires_at` or `expiresAt`, RFC 3339 or seconds since the
    /// epoch). None when the provider says nothing.
    #[must_use]
    pub fn expires_at(&self, now: i64) -> Option<i64> {
        let seconds = |value: &Value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        };
        if let Some(lasts) = self.0.get("expires_in").and_then(seconds) {
            return Some(now.saturating_add(lasts.saturating_mul(1_000)));
        }
        let at = self
            .0
            .get("expires_at")
            .or_else(|| self.0.get("expiresAt"))?;
        at.as_str()
            .and_then(millis_of)
            .or_else(|| seconds(at).map(|epoch| epoch.saturating_mul(1_000)))
    }

    /// The scopes the provider granted, when it said: a space- or
    /// comma-separated `scope`, or a list.
    #[must_use]
    pub fn scopes(&self) -> Option<Vec<String>> {
        let mut scopes = match self.0.get("scope")? {
            Value::String(text) => text
                .split([' ', ','])
                .filter(|scope| !scope.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>(),
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => return None,
        };
        scopes.sort();
        scopes.dedup();
        Some(scopes)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::Tokens;

    /// Every way a provider says when its token ends reads to the same
    /// moment, and a provider that says nothing reads to none.
    #[test]
    fn an_expiry_reads_however_the_provider_says_it() -> Result<(), String> {
        let now = 1_000_000;
        let read = |answer| Tokens::from_answer(answer).map(|tokens| tokens.expires_at(now));
        assert_eq!(
            read(json!({"access_token": "a", "expires_in": 1800}))?,
            Some(now + 1_800_000)
        );
        assert_eq!(
            read(json!({"access_token": "a", "expires_in": "1800"}))?,
            Some(now + 1_800_000)
        );
        assert_eq!(
            read(json!({"access_token": "a", "expiresAt": "2026-12-02T08:00:00Z"}))?,
            crate::time::millis_of("2026-12-02T08:00:00Z")
        );
        assert_eq!(
            read(json!({"access_token": "a", "expires_at": 1_800_000_000}))?,
            Some(1_800_000_000_000)
        );
        assert_eq!(read(json!({"access_token": "a"}))?, None);
        assert!(Tokens::from_answer(json!({"refresh_token": "r"})).is_err());
        Ok(())
    }

    /// A refresh that gives no refresh token keeps the one before; one that
    /// gives a new one replaces it. Granted scopes read from a string or a
    /// list.
    #[test]
    fn a_refresh_token_carries_over_only_when_none_is_given() -> Result<(), String> {
        let before = Tokens::from_answer(json!({"access_token": "a", "refresh_token": "r1"}))?;
        let kept = Tokens::from_answer(json!({"access_token": "b"}))?.carrying(&before);
        assert_eq!(kept.refresh_token(), Some("r1"));
        let rotated = Tokens::from_answer(json!({"access_token": "b", "refresh_token": "r2"}))?
            .carrying(&before);
        assert_eq!(rotated.refresh_token(), Some("r2"));
        let scoped = Tokens::from_answer(json!({"access_token": "a", "scope": "b a,c a"}))?;
        assert_eq!(
            scoped.scopes(),
            Some(vec!["a".into(), "b".into(), "c".into()])
        );
        assert_eq!(format!("{before:?}"), "Tokens { .. }");
        Ok(())
    }
}
