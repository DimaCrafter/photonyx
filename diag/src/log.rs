use crate::Error;
use std::{
    env,
    io::{self, IsTerminal, Write},
    sync::OnceLock,
};
use unicode_width::UnicodeWidthChar;

/// Without a known width, an error with no details is still printed in one line up to this width
const SINGLE_LINE_LIMIT: usize = 100;
const RULE_LIMIT: usize = 80;
const MIN_TEXT_WIDTH: usize = 10;

const RESET: &str = "\x1B[0m";
const BOLD: &str = "\x1B[1m";
const DIM: &str = "\x1B[2m";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Level {
    Info,
    Ok,
    Warning,
    Error,
}

impl Level {
    fn name(self) -> &'static str {
        return match self {
            Level::Info => "INFO",
            Level::Ok => "OK",
            Level::Warning => "WARN",
            Level::Error => "ERR",
        };
    }

    fn label_width(self) -> usize {
        return self.name().len() + 2;
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Palette {
    Rgb,
    Named,
    Ansi,
}

impl Palette {
    fn from_env() -> Self {
        return match env::var("COLORTERM").as_deref() {
            Ok("truecolor" | "x24" | "24bit") => Palette::Rgb,
            Ok("256color" | "ansi256") => Palette::Named,
            _ => Palette::Ansi,
        };
    }

    fn color(self, level: Level, offset: u8) -> String {
        return match self {
            Palette::Rgb => {
                let rgb = match level {
                    Level::Info => "80;174;248",
                    Level::Ok => "0;192;64",
                    Level::Warning => "255;112;0",
                    Level::Error => "224;0;0",
                };

                format!("\x1B[{};2;{rgb}m", offset + 8)
            }
            Palette::Named => {
                let code = match level {
                    Level::Info => 39,
                    Level::Ok => 35,
                    Level::Warning => 202,
                    Level::Error => 160,
                };

                format!("\x1B[{};5;{code}m", offset + 8)
            }
            Palette::Ansi => {
                let code = match level {
                    Level::Info => 6,
                    Level::Ok => 2,
                    Level::Warning => 3,
                    Level::Error => 1,
                };

                format!("\x1B[{}m", offset + code)
            }
        };
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Style {
    palette: Option<Palette>,
    width: Option<usize>,
}

impl Style {
    fn label(&self, level: Level) -> String {
        return match self.palette {
            Some(palette) => format!(
                "{}{BOLD} {} {RESET}",
                palette.color(level, 40),
                level.name()
            ),
            None => format!("[{}]", level.name()),
        };
    }

    fn paint(&self, level: Level, text: &str) -> String {
        return match self.palette {
            Some(palette) => format!("{}{text}{RESET}", palette.color(level, 30)),
            None => text.to_owned(),
        };
    }
}

#[derive(Clone, Copy)]
enum Stream {
    Out,
    Err,
}

impl Stream {
    fn style(self) -> Style {
        static OUT: OnceLock<Style> = OnceLock::new();
        static ERR: OnceLock<Style> = OnceLock::new();

        return *match self {
            Stream::Out => OUT.get_or_init(|| detect(io::stdout().is_terminal(), 1)),
            Stream::Err => ERR.get_or_init(|| detect(io::stderr().is_terminal(), 2)),
        };
    }

    /// The whole block in one write, so lines of parallel threads do not interleave
    fn write(self, text: &str) {
        let _ = match self {
            Stream::Out => io::stdout().lock().write_all(text.as_bytes()),
            Stream::Err => io::stderr().lock().write_all(text.as_bytes()),
        };
    }
}

fn detect(terminal: bool, fd: i32) -> Style {
    if !terminal {
        return Style {
            palette: None,
            width: None,
        };
    }

    let no_color = env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
        || env::var("TERM").is_ok_and(|term| term == "dumb");

    return Style {
        palette: if no_color {
            None
        } else {
            Some(Palette::from_env())
        },
        width: terminal_width(fd).or_else(|| {
            env::var("COLUMNS")
                .ok()?
                .trim()
                .parse()
                .ok()
                .filter(|&width| width > 0)
        }),
    };
}

#[cfg(unix)]
fn terminal_width(fd: i32) -> Option<usize> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) };
    return if result == 0 && size.ws_col > 0 {
        Some(size.ws_col as usize)
    } else {
        None
    };
}

#[cfg(not(unix))]
fn terminal_width(_fd: i32) -> Option<usize> {
    return None;
}

pub fn error(headline: &str, error: &Error) {
    Stream::Err.write(&render_error(
        &Stream::Err.style(),
        Level::Error,
        headline,
        error,
    ));
}

/// `Error` shown as a warning: the same layout under `WARN`
pub fn warning_error(headline: &str, error: &Error) {
    Stream::Err.write(&render_error(
        &Stream::Err.style(),
        Level::Warning,
        headline,
        error,
    ));
}

pub fn error_text(headline: &str) {
    Stream::Err.write(&render_line(&Stream::Err.style(), Level::Error, headline));
}

pub fn warning(text: &str) {
    Stream::Err.write(&render_line(&Stream::Err.style(), Level::Warning, text));
}

pub fn info(text: &str) {
    Stream::Out.write(&render_line(&Stream::Out.style(), Level::Info, text));
}

pub fn ok(text: &str) {
    Stream::Out.write(&render_line(&Stream::Out.style(), Level::Ok, text));
}

pub const WARNING_SIGN: &str = "⚠";

pub fn warning_note(text: &str) -> String {
    return paint_warning(&format!("{WARNING_SIGN} {text}"));
}

pub fn paint_warning(text: &str) -> String {
    return Stream::Out.style().paint(Level::Warning, text);
}

pub fn paint_dimmed(text: &str) -> String {
    return match Stream::Out.style().palette {
        Some(_) => format!("{DIM}{text}{RESET}"),
        None => text.to_owned(),
    };
}

fn render_line(style: &Style, level: Level, text: &str) -> String {
    let mut out = String::new();
    push_headline(&mut out, style, level, text);
    return out;
}

fn push_headline(out: &mut String, style: &Style, level: Level, text: &str) {
    let indent = level.label_width() + 1;
    out.push_str(&style.label(level));
    out.push(' ');

    match style.width {
        Some(width) => {
            let text_width = width.saturating_sub(indent).max(MIN_TEXT_WIDTH);
            for (index, line) in wrap(text, text_width, text_width).iter().enumerate() {
                if index > 0 {
                    out.push_str(&" ".repeat(indent));
                }

                out.push_str(line);
                out.push('\n');
            }
        }
        None => {
            out.push_str(text);
            out.push('\n');
        }
    }
}

fn render_error(style: &Style, level: Level, headline: &str, error: &Error) -> String {
    let body: Vec<String> = error
        .to_string()
        .split('\n')
        .chain(error.details().iter().flat_map(|detail| detail.split('\n')))
        .map(str::to_owned)
        .collect();

    if body.len() == 1 {
        let line = format!("{headline}: {}", body[0]);
        let limit = style.width.unwrap_or(SINGLE_LINE_LIMIT);
        if level.label_width() + 1 + display_width(&line) <= limit {
            return render_line(style, level, &line);
        }
    }

    let mut out = String::new();
    push_headline(&mut out, style, level, headline);

    match style.width {
        Some(width) => {
            let gutter = style.paint(level, "│");
            let first = width.saturating_sub(3).max(MIN_TEXT_WIDTH);
            let rest = width.saturating_sub(5).max(MIN_TEXT_WIDTH);

            for line in &body {
                if line.is_empty() {
                    out.push_str(&format!(" {gutter}\n"));
                    continue;
                }

                for (index, part) in wrap(line, first, rest).iter().enumerate() {
                    let indent = if index == 0 { " " } else { "   " };
                    out.push_str(&format!(" {gutter}{indent}{part}\n"));
                }
            }

            out.push_str(&format!(" {}\n", style.paint(level, "└─")));
        }
        None => {
            for line in &body {
                if line.is_empty() {
                    out.push('\n');
                } else {
                    out.push_str(&format!("   {line}\n"));
                }
            }

            let longest = body
                .iter()
                .map(|line| display_width(line))
                .max()
                .unwrap_or(0);
            let rule = "─".repeat((longest + 2).clamp(2, RULE_LIMIT));
            out.push_str(&format!(" {}\n", style.paint(level, &rule)));
        }
    }

    return out;
}

fn display_width(text: &str) -> usize {
    let mut width = 0;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1B' {
            if chars.next() == Some('[') {
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }

            continue;
        }

        width += ch.width().unwrap_or(0);
    }

    return width;
}

fn wrap(text: &str, first: usize, rest: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut width = 0;
    let mut limit = first;

    for ch in text.chars() {
        let ch_width = ch.width().unwrap_or(0);

        while width + ch_width > limit && !line.is_empty() {
            if ch == ' ' {
                break;
            }

            let tail = match break_at(&line, limit) {
                Some(at) => line.split_off(at),
                None => String::new(),
            };

            lines.push(line.trim_end().to_owned());
            line = tail.trim_start().to_owned();
            width = display_width(&line);
            limit = rest;
        }

        if width + ch_width > limit && ch == ' ' {
            lines.push(line.trim_end().to_owned());
            line.clear();
            width = 0;
            limit = rest;
            continue;
        }

        if line.is_empty() && ch == ' ' && !lines.is_empty() {
            continue;
        }

        line.push(ch);
        width += ch_width;
    }

    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }

    return lines;
}

fn break_at(line: &str, limit: usize) -> Option<usize> {
    let after_space = line
        .rfind(' ')
        .map(|at| at + 1)
        .filter(|&at| !line[..at].trim().is_empty());
    let after_colon = line
        .rfind(": ")
        .map(|at| at + 2)
        .filter(|&at| display_width(&line[..at]) * 3 >= limit * 2);

    return after_colon.or(after_space);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::err;

    const PLAIN: Style = Style {
        palette: None,
        width: None,
    };

    fn width(width: usize) -> Style {
        return Style {
            palette: None,
            width: Some(width),
        };
    }

    fn migration_error() -> Error {
        return err!("ERROR (23502): null value in column \"email\" violates not-null constraint")
            .context("migrations/0003_users.sql")
            .detail("DETAIL: Failing row contains (5, null).");
    }

    #[test]
    fn short_error_is_one_line() {
        let error = err!("schema `app` does not exist");
        assert_eq!(
            render_error(&PLAIN, Level::Error, "Connect to `main`", &error),
            "[ERR] Connect to `main`: schema `app` does not exist\n"
        );
        assert_eq!(
            render_error(&width(80), Level::Error, "Connect to `main`", &error),
            "[ERR] Connect to `main`: schema `app` does not exist\n"
        );
    }

    #[test]
    fn short_error_wider_than_terminal_gets_a_frame() {
        let error = err!("schema `app` does not exist");
        assert_eq!(
            render_error(&width(40), Level::Error, "Connect to `main`", &error),
            concat!(
                "[ERR] Connect to `main`\n",
                " │ schema `app` does not exist\n",
                " └─\n"
            )
        );
    }

    #[test]
    fn known_width_wraps_inside_the_frame() {
        assert_eq!(
            render_error(
                &width(50),
                Level::Error,
                "Apply migrations to `main`",
                &migration_error()
            ),
            concat!(
                "[ERR] Apply migrations to `main`\n",
                " │ migrations/0003_users.sql: ERROR (23502):\n",
                " │   null value in column \"email\" violates\n",
                " │   not-null constraint\n",
                " │ DETAIL: Failing row contains (5, null).\n",
                " └─\n"
            )
        );
    }

    #[test]
    fn unknown_width_has_no_frame_and_ends_with_a_rule() {
        assert_eq!(render_error(&PLAIN, Level::Error, "Apply migrations to `main`", &migration_error()), format!(concat!(
			"[ERR] Apply migrations to `main`\n",
			"   migrations/0003_users.sql: ERROR (23502): null value in column \"email\" violates not-null constraint\n",
			"   DETAIL: Failing row contains (5, null).\n",
			" {}\n"
		), "─".repeat(RULE_LIMIT)));
    }

    #[test]
    fn rule_is_as_long_as_the_longest_line() {
        let error = err!("--db is required")
            .detail("")
            .detail("usage: onyx models plan --db <name>");
        assert_eq!(
            render_error(&PLAIN, Level::Error, "Plan migrations", &error),
            format!(
                concat!(
                    "[ERR] Plan migrations\n",
                    "   --db is required\n",
                    "\n",
                    "   usage: onyx models plan --db <name>\n",
                    " {}\n"
                ),
                "─".repeat(37)
            )
        );
    }

    #[test]
    fn empty_detail_keeps_the_frame() {
        let error = err!("--db is required")
            .detail("")
            .detail("usage: onyx models plan --db <name>");
        assert_eq!(
            render_error(&width(80), Level::Error, "Plan migrations", &error),
            concat!(
                "[ERR] Plan migrations\n",
                " │ --db is required\n",
                " │\n",
                " │ usage: onyx models plan --db <name>\n",
                " └─\n"
            )
        );
    }

    #[test]
    fn newline_in_a_string_error_becomes_a_line() {
        let error = Error::from(
            "ERROR (42P01): relation does not exist\nHINT: check search_path".to_owned(),
        );
        assert_eq!(
            render_error(&width(80), Level::Error, "Query `main`", &error),
            concat!(
                "[ERR] Query `main`\n",
                " │ ERROR (42P01): relation does not exist\n",
                " │ HINT: check search_path\n",
                " └─\n"
            )
        );
    }

    #[test]
    fn warning_uses_the_same_layout() {
        assert_eq!(
            render_error(
                &width(50),
                Level::Warning,
                "Check models of `main`",
                &err!("no connection")
            ),
            "[WARN] Check models of `main`: no connection\n"
        );
        assert_eq!(
            render_error(
                &width(30),
                Level::Warning,
                "Check models of `main`",
                &err!("no connection")
            ),
            concat!(
                "[WARN] Check models of `main`\n",
                " │ no connection\n",
                " └─\n"
            )
        );
    }

    #[test]
    fn labels_keep_their_width_without_color() {
        for level in [Level::Info, Level::Ok, Level::Warning, Level::Error] {
            assert_eq!(PLAIN.label(level).len(), level.label_width());
            let colored = Style {
                palette: Some(Palette::Ansi),
                width: None,
            }
            .label(level);
            assert_eq!(display_width(&colored), level.label_width());
        }
    }

    #[test]
    fn colored_frame() {
        let style = Style {
            palette: Some(Palette::Ansi),
            width: Some(40),
        };
        let out = render_error(
            &style,
            Level::Error,
            "Connect to `main`",
            &err!("schema `app` does not exist"),
        );
        assert_eq!(
            out,
            concat!(
                "\x1B[41m\x1B[1m ERR \x1B[0m Connect to `main`\n",
                " \x1B[31m│\x1B[0m schema `app` does not exist\n",
                " \x1B[31m└─\x1B[0m\n"
            )
        );
    }

    #[test]
    fn long_headline_wraps_under_itself() {
        assert_eq!(
            render_line(
                &width(30),
                Level::Warning,
                "driver `pg` has no schema dialect, skipped"
            ),
            concat!(
                "[WARN] driver `pg` has no\n",
                "       schema dialect, skipped\n"
            )
        );
    }

    #[test]
    fn wrap_prefers_colon_and_cuts_long_words() {
        assert_eq!(
            wrap("models/user.yml: field `email`: unknown type", 34, 34),
            ["models/user.yml: field `email`:", "unknown type"]
        );
        assert_eq!(
            wrap("a: bbbbbbbbbbbb cccc", 16, 16),
            ["a: bbbbbbbbbbbb", "cccc"]
        );
        assert_eq!(
            wrap("/very/long/path/without/spaces", 10, 10),
            ["/very/long", "/path/with", "out/spaces"]
        );
        assert_eq!(wrap("", 10, 10), [""]);
    }

    #[test]
    fn width_counts_screen_columns() {
        assert_eq!(display_width("схема"), 5);
        assert_eq!(display_width("表"), 2);
        assert_eq!(display_width("\x1B[38;2;224;0;0mred\x1B[0m"), 3);
    }
}
