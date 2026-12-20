//! The fixture script language: one command per line, run in order.
//!
//! The command set is documented in the crate docs. Parsing is deliberately tiny: the first
//! word picks the command; paths are words (quote with `'…'` or `"…"` to include spaces); file
//! text and commit messages are the rest of the line, taken literally except for the escapes
//! `\n`, `\t`, `\r`, `\\` and `\xHH`.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use crate::TestRepo;

/// Runs every line of `script` in `repo`, panicking at the first line that fails.
pub(crate) fn run(repo: &TestRepo, script: &str) {
    for (number, raw) in script.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Err(message) = step(repo, line) {
            panic!("script line {}: `{line}`: {message}", number + 1);
        }
    }
}

fn step(repo: &TestRepo, line: &str) -> Result<(), String> {
    let (command, rest) = split_first(line);
    match command {
        "write" | "append" | "printf" => {
            let (path, text) = split_word(rest)?;
            let mut bytes = unescape(text)?;
            if command != "printf" {
                bytes.push(b'\n');
            }
            if command == "append" {
                let mut existing = fs::read(repo.path().join(&path)).unwrap_or_default();
                existing.extend_from_slice(&bytes);
                bytes = existing;
            }
            repo.write(&path, bytes);
        }
        "rm" => {
            let path = repo.path().join(single_word(rest)?);
            let removed = if path.is_dir() && !path.is_symlink() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            removed.map_err(|error| error.to_string())?;
        }
        "mkdir" => {
            fs::create_dir_all(repo.path().join(single_word(rest)?))
                .map_err(|error| error.to_string())?;
        }
        "mv" => {
            let [from, to] = two_words(rest)?;
            let to = repo.path().join(to);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            fs::rename(repo.path().join(from), to).map_err(|error| error.to_string())?;
        }
        "chmod" => {
            let [mode, path] = two_words(rest)?;
            chmod(&repo.path().join(path), &mode)?;
        }
        "symlink" => {
            let [target, link] = two_words(rest)?;
            std::os::unix::fs::symlink(target, repo.path().join(link))
                .map_err(|error| error.to_string())?;
        }
        "add" => {
            let mut args = vec!["add".to_owned(), "--".to_owned()];
            args.extend(words(rest)?);
            git(repo, &args, Expect::Success)?;
        }
        "commit" => {
            if rest.is_empty() {
                return Err("commit needs a message".to_owned());
            }
            let message = String::from_utf8(unescape(rest)?).map_err(|error| error.to_string())?;
            git(repo, &["add", "-A"], Expect::Success)?;
            git(repo, &["commit", "-q", "-m", &message], Expect::Success)?;
        }
        "branch" | "switch" | "tag" => {
            let mut args = vec![command.to_owned()];
            args.extend(words(rest)?);
            git(repo, &args, Expect::Success)?;
        }
        "merge" => {
            let mut args = vec!["merge".to_owned(), "-q".to_owned(), "--no-edit".to_owned()];
            args.extend(words(rest)?);
            git(repo, &args, Expect::Success)?;
        }
        "git" => git(repo, &words(rest)?, Expect::Success)?,
        "git!" => git(repo, &words(rest)?, Expect::Anything)?,
        other => return Err(format!("unknown command `{other}`")),
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    Success,
    Anything,
}

fn git(repo: &TestRepo, args: &[impl AsRef<str>], expect: Expect) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let output = repo.git_output(&args);
    if expect == Expect::Success && !output.status.success() {
        return Err(format!(
            "git exited with {}:\n{}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    Ok(())
}

fn chmod(path: &Path, mode: &str) -> Result<(), String> {
    let mut permissions = fs::metadata(path)
        .map_err(|error| error.to_string())?
        .permissions();
    let bits = permissions.mode();
    permissions.set_mode(match mode {
        "+x" => bits | 0o111,
        "-x" => bits & !0o111,
        other => return Err(format!("chmod takes +x or -x, not `{other}`")),
    });
    fs::set_permissions(path, permissions).map_err(|error| error.to_string())
}

/// Splits off the first whitespace-delimited token (unquoted) and the trimmed remainder.
fn split_first(line: &str) -> (&str, &str) {
    match line.split_once(char::is_whitespace) {
        Some((first, rest)) => (first, rest.trim_start()),
        None => (line, ""),
    }
}

/// Splits off one (possibly quoted) word and returns the remainder after one separator.
fn split_word(input: &str) -> Result<(String, &str), String> {
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    for (index, ch) in input.char_indices() {
        match (quote, ch) {
            (None, '\'' | '"') => {
                quote = Some(ch);
                started = true;
            }
            (Some(open), _) if ch == open => quote = None,
            (None, ch) if ch.is_whitespace() => {
                if started {
                    return Ok((word, input.get(index + ch.len_utf8()..).unwrap_or_default()));
                }
            }
            (_, ch) => {
                word.push(ch);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".to_owned());
    }
    if !started {
        return Err("missing argument".to_owned());
    }
    Ok((word, ""))
}

fn words(mut input: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    while !input.trim().is_empty() {
        let (word, rest) = split_word(input)?;
        out.push(word);
        input = rest;
    }
    Ok(out)
}

fn single_word(input: &str) -> Result<String, String> {
    match words(input)?.as_slice() {
        [word] => Ok(word.clone()),
        _ => Err("expected exactly one argument".to_owned()),
    }
}

fn two_words(input: &str) -> Result<[String; 2], String> {
    match words(input)?.as_slice() {
        [first, second] => Ok([first.clone(), second.clone()]),
        _ => Err("expected exactly two arguments".to_owned()),
    }
}

/// Decodes `\n`, `\t`, `\r`, `\\` and `\xHH`; every other byte is taken literally.
fn unescape(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        match bytes.next() {
            Some(b'n') => out.push(b'\n'),
            Some(b't') => out.push(b'\t'),
            Some(b'r') => out.push(b'\r'),
            Some(b'\\') => out.push(b'\\'),
            Some(b'x') => {
                let hex = [bytes.next(), bytes.next()];
                let [Some(high), Some(low)] = hex else {
                    return Err("`\\x` needs two hex digits".to_owned());
                };
                let digits = std::str::from_utf8(&[high, low])
                    .map_err(|error| error.to_string())?
                    .to_owned();
                out.push(u8::from_str_radix(&digits, 16).map_err(|error| error.to_string())?);
            }
            Some(other) => return Err(format!("unknown escape `\\{}`", char::from(other))),
            None => return Err("trailing backslash".to_owned()),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_honour_quotes() {
        assert_eq!(
            words(r#"a 'b c' "d e"f"#).unwrap(),
            vec!["a".to_owned(), "b c".to_owned(), "d ef".to_owned()]
        );
        assert!(words("'open").is_err());
    }

    #[test]
    fn text_after_the_path_is_literal_with_escapes() {
        let (path, text) = split_word("'dir/a b.txt' one  two\\n\\x00").unwrap();
        assert_eq!(path, "dir/a b.txt");
        assert_eq!(unescape(text).unwrap(), b"one  two\n\0");
        assert!(unescape("\\q").is_err());
    }
}
