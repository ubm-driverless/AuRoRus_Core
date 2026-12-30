//! The colored lines a [`crate::Runner`] and its [`crate::Captain`] print.

use std::fmt;
use time::OffsetDateTime;

/// Colors used to tag a log line. Values are ANSI SGR parameters (without the
/// leading `\x1b[` or trailing `m`), always paired with bold.
#[derive(Clone, Copy)]
pub(crate) enum LogColor {
    Pink,
    Orange,
    Green,
    Yellow,
    Red,
}

impl LogColor {
    fn sgr(self) -> &'static str {
        match self {
            Self::Pink => "38;5;213",
            Self::Orange => "38;5;208",
            Self::Green => "32",
            Self::Yellow => "33",
            Self::Red => "31",
        }
    }
}

/// The local time - or UTC, where the offset can't be told: on Unix, that may be
/// refused once there are several threads.
pub(crate) fn local_now() -> OffsetDateTime {
    OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc())
}

/// Formats `message` as one `[Runner hh:mm:ss] - ...` line, in bold `color`.
/// Callers choose the output stream (`println!`/`eprintln!`) themselves.
pub(crate) fn format_line(color: LogColor, message: impl fmt::Display) -> String {
    let now = local_now();
    format!(
        "\x1b[{};1m[Runner {:02}:{:02}:{:02}] - {message}\x1b[0m",
        color.sgr(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

/// `T`'s type name with every module path stripped - `std::any::type_name` gives
/// e.g. `alloc::vec::Vec<some_crate::Item>`, this gives `Vec<Item>`.
pub(crate) fn short_type_name<T: ?Sized>() -> String {
    let full = std::any::type_name::<T>();
    let mut short = String::with_capacity(full.len());
    let mut segment_start = 0;
    for (i, c) in full.char_indices() {
        if c.is_alphanumeric() || c == '_' || c == ':' {
            continue;
        }
        short.push_str(last_path_segment(&full[segment_start..i]));
        short.push(c);
        segment_start = i + c.len_utf8();
    }
    short.push_str(last_path_segment(&full[segment_start..]));
    short
}

fn last_path_segment(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}
