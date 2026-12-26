use std::{fmt, io};

#[derive(Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
    context: Vec<String>,
    details: Vec<String>,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        return Error {
            message: message.into(),
            context: Vec::new(),
            details: Vec::new(),
        };
    }

    /// For errors like the ones of `libloading`, where the reason is only in `source`
    pub fn from_deepest(error: &dyn std::error::Error) -> Self {
        let mut deepest = error;
        while let Some(source) = deepest.source() {
            deepest = source;
        }

        return Error::new(deepest.to_string());
    }

    pub fn context(mut self, what: impl Into<String>) -> Self {
        let what = what.into();
        if !what.is_empty() && !self.has_link(&what) {
            self.context.push(what);
        }

        return self;
    }

    pub fn detail(mut self, line: impl Into<String>) -> Self {
        self.details.push(line.into());
        return self;
    }

    pub fn message(&self) -> &str {
        return &self.message;
    }

    pub fn details(&self) -> &[String] {
        return &self.details;
    }

    pub fn chain(&self) -> impl Iterator<Item = &str> {
        return self
            .context
            .iter()
            .rev()
            .map(String::as_str)
            .chain(std::iter::once(self.message.as_str()));
    }

    /// `String` errors of not yet converted code have their links glued into the message
    fn has_link(&self, what: &str) -> bool {
        if self.context.iter().any(|link| link == what) {
            return true;
        }

        let prefix = format!("{what}: ");
        return self.message.starts_with(&prefix) || self.message.contains(&format!(": {prefix}"));
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for link in self.context.iter().rev() {
            write!(f, "{link}: ")?;
        }

        return f.write_str(&self.message);
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)?;
        for line in &self.details {
            write!(f, "\n{line}")?;
        }

        return Ok(());
    }
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        return Error::new(message);
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Self {
        return Error::new(message);
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        return Error::new(error.to_string());
    }
}

impl From<json::Error> for Error {
    fn from(error: json::Error) -> Self {
        return Error::new(format!("invalid JSON: {error}"));
    }
}

pub trait Context<T> {
    fn context(self, what: impl Into<String>) -> Result<T, Error>;

    fn with_context(self, what: impl FnOnce() -> String) -> Result<T, Error>;
}

impl<T, E: Into<Error>> Context<T> for Result<T, E> {
    fn context(self, what: impl Into<String>) -> Result<T, Error> {
        return self.map_err(|error| error.into().context(what));
    }

    fn with_context(self, what: impl FnOnce() -> String) -> Result<T, Error> {
        return self.map_err(|error| error.into().context(what()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::err;

    fn read(path: &str) -> Result<(), Error> {
        return Err(err!("unknown type `strng`"))
            .context("field `email`")
            .context(path);
    }

    #[test]
    fn chain_goes_from_outer_to_inner() {
        let error = read("models/user.yml").unwrap_err();
        assert_eq!(
            error.to_string(),
            "models/user.yml: field `email`: unknown type `strng`"
        );
        assert_eq!(
            error.chain().collect::<Vec<_>>(),
            ["models/user.yml", "field `email`", "unknown type `strng`"]
        );
    }

    #[test]
    fn same_link_is_added_once() {
        let error = read("models/user.yml")
            .context("field `email`")
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "models/user.yml: field `email`: unknown type `strng`"
        );
    }

    #[test]
    fn link_glued_into_string_message_is_not_repeated() {
        let result: Result<(), String> = Err("snapshot: main.User: unknown type".to_owned());
        assert_eq!(
            result.context("snapshot").unwrap_err().to_string(),
            "snapshot: main.User: unknown type"
        );

        let result: Result<(), String> = Err("a: snapshot: b".to_owned());
        assert_eq!(
            result.context("snapshot").unwrap_err().to_string(),
            "a: snapshot: b"
        );
    }

    #[test]
    fn link_inside_a_word_is_not_a_repeat() {
        let result: Result<(), String> = Err("old snapshot: b".to_owned());
        assert_eq!(
            result.context("snapshot").unwrap_err().to_string(),
            "snapshot: old snapshot: b"
        );
    }

    #[test]
    fn details_are_not_in_display() {
        let error =
            err!("ERROR (23502): null value").detail("DETAIL: Failing row contains (5, null).");
        assert_eq!(error.to_string(), "ERROR (23502): null value");
        assert_eq!(
            format!("{error:?}"),
            "ERROR (23502): null value\nDETAIL: Failing row contains (5, null)."
        );
    }

    #[test]
    fn deepest_source_is_the_message() {
        #[derive(Debug)]
        struct Outer(io::Error);

        impl fmt::Display for Outer {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                return f.write_str("dlopen failed");
            }
        }

        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                return Some(&self.0);
            }
        }

        let inner = io::Error::other("a.so: file too short");
        assert_eq!(
            Error::from_deepest(&inner).to_string(),
            "a.so: file too short"
        );
        assert_eq!(
            Error::from_deepest(&Outer(inner)).to_string(),
            "a.so: file too short"
        );
    }

    #[test]
    fn question_mark_converts() {
        fn parse() -> Result<json::JsonValue, Error> {
            return Ok(json::parse("{")?);
        }

        assert!(parse()
            .unwrap_err()
            .to_string()
            .starts_with("invalid JSON: "));
    }
}
