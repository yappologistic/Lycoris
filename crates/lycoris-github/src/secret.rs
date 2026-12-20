//! [`Secret`]: a token that never prints.

use std::fmt;

/// An access token (OAuth, personal access token or one borrowed from the `gh` CLI).
///
/// `Debug` and `Display` print `***`, so a token cannot reach a log line, a panic message or
/// an error's text by accident. [`Secret::new`] and [`Secret::expose`] are the only ways in
/// and out; `lycoris-state` converts between this and the store's token type by value, so a
/// token is never a bare `String` anywhere else.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    /// Wraps a token.
    pub fn new(token: String) -> Secret {
        Secret(token)
    }

    /// The token itself, for the one place that must send it (an `Authorization` header or a
    /// credential reply to git).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

#[cfg(test)]
mod tests {
    use super::Secret;

    #[test]
    fn formatting_hides_the_token() {
        let secret = Secret::new("gho_hunter2".to_owned());
        assert_eq!(format!("{secret:?}"), "***");
        assert_eq!(format!("{secret}"), "***");
        assert_eq!(format!("{secret:#?}"), "***");
        assert_eq!(secret.expose(), "gho_hunter2");
    }
}
