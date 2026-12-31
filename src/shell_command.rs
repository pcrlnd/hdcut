//! Quoting and printing of a command line (the ffmpeg commands shown to the user), split into tokens
//! with a kind each for colouring. Pure logic: no UI and no process is started.

#![allow(dead_code)] // used by later modules

use std::path::{Path, PathBuf};

/// What a token of the command is, for the colour it gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A program (a name or a path).
    Binary,
    /// A `-x` option.
    Option,
    /// An argument value: `-`, a number or the value of an option.
    Value,
    /// The input or output file.
    File,
    /// The `|` between the two programs.
    Pipe,
}

/// One word of the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    /// Already quoted for the shell.
    pub text: String,
}

pub fn token(kind: Kind, text: impl Into<String>) -> Token {
    Token { kind, text: text.into() }
}

/// Quotes `arg` for a shell. Unix (sh): single quotes unless it only has letters, digits and `_-./:=,+@%`.
/// Windows (cmd.exe): double quotes unless it only has letters, digits and `_-./\:+@`.
pub fn quote(arg: &str, windows: bool) -> String {
    if windows {
        let plain = !arg.is_empty() && arg.chars().all(|c| c.is_alphanumeric() || "_-./\\:+@".contains(c));
        if plain { arg.to_owned() } else { format!("\"{arg}\"") }
    } else {
        let plain = !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "_-./:=,+@%".contains(c));
        if plain { arg.to_owned() } else { format!("'{}'", arg.replace('\'', "'\\''")) }
    }
}

/// The tokens joined with single spaces.
pub fn text(tokens: &[Token]) -> String {
    tokens.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// The full path of a tool: `ffmpeg::locate` may return a bare name that was found through PATH.
pub fn full_path(tool: &Path) -> PathBuf {
    if tool.parent().is_some_and(|p| !p.as_os_str().is_empty()) {
        return std::path::absolute(tool).unwrap_or_else(|_| tool.to_path_buf());
    }
    std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join(tool)).find(|p| p.is_file()))
        .unwrap_or_else(|| tool.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote("a/b-c.mkv", false), "a/b-c.mkv");
        assert_eq!(quote("a b", false), "'a b'");
        assert_eq!(quote("it's", false), "'it'\\''s'");
        assert_eq!(quote("a&b", false), "'a&b'");
        assert_eq!(quote("", false), "''");
        assert_eq!(quote("C:\\x\\a.mkv", true), "C:\\x\\a.mkv");
        assert_eq!(quote("C:\\my dir\\a.mkv", true), "\"C:\\my dir\\a.mkv\"");
        assert_eq!(quote("it's", true), "\"it's\"");
        assert_eq!(quote("a&b", true), "\"a&b\"");
    }

    #[test]
    fn tokens_are_joined_with_spaces() {
        let t = [token(Kind::Binary, "ffmpeg"), token(Kind::Option, "-i"), token(Kind::File, quote("a b.mkv", false))];
        assert_eq!(text(&t), "ffmpeg -i 'a b.mkv'");
    }
}
