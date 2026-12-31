//! Turns a recording into a page that plays it back: a diagram of who writes and
//! who reads which topic, whose lines light up as the topics were written. See
//! `documentation/viewing.md`.

mod data;
mod layout;

use aurorus::debug_format::DebugFileReader;
use data::Options;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const USAGE: &str = "\
Turns a recording into a page that plays it back.

Usage: aurorus-view [OPTIONS] <RECORDING>

Options:
  -o, --output <FILE>   Where to write the page [default: the recording's name,
                        ending in .html]
      --topic-values    Also put the topics' values in the page, not only how they
                        are made up
      --from <SECONDS>  Leave out what was before
      --to <SECONDS>    Leave out what was after
      --no-open         Don't open the page in the browser
  -h, --help            Print this";

/// At the start of every page: a file that has it can be overwritten.
const MARK: &str = "<!DOCTYPE html>\n<!-- Made by aurorus-view -->\n";

#[derive(Debug, PartialEq)]
struct Arguments {
    recording: PathBuf,
    output: Option<PathBuf>,
    options: Options,
    opens: bool,
}

/// `None` if asked for help.
fn parse(arguments: impl IntoIterator<Item = String>) -> Result<Option<Arguments>, String> {
    let mut arguments = arguments.into_iter();
    let mut recording = None;
    let mut output = None;
    let mut opens = true;
    let mut options = Options {
        with_values: false,
        from_us: 0,
        to_us: u64::MAX,
    };
    while let Some(argument) = arguments.next() {
        let mut value = || {
            arguments
                .next()
                .ok_or_else(|| format!("{argument} needs a value"))
        };
        match argument.as_str() {
            "-h" | "--help" => return Ok(None),
            "-o" | "--output" => output = Some(PathBuf::from(value()?)),
            "--topic-values" => options.with_values = true,
            "--no-open" => opens = false,
            "--from" => options.from_us = microseconds(&value()?)?,
            "--to" => options.to_us = microseconds(&value()?)?,
            other if other.starts_with('-') => return Err(format!("there is no option {other}")),
            path if recording.is_none() => recording = Some(PathBuf::from(path)),
            other => return Err(format!("one recording at a time: what is {other:?}?")),
        }
    }
    if options.from_us > options.to_us {
        return Err("--from is after --to".to_string());
    }
    Ok(Some(Arguments {
        recording: recording.ok_or("which recording?")?,
        output,
        options,
        opens,
    }))
}

fn microseconds(seconds: &str) -> Result<u64, String> {
    let number = seconds.parse::<f64>().ok();
    number
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(|seconds| (seconds * 1e6).round() as u64)
        .ok_or_else(|| format!("{seconds:?} isn't a number of seconds"))
}

fn page(data: &data::Data) -> Result<String, String> {
    let json = serde_json::to_string(data).map_err(|err| err.to_string())?;
    // So that no text in it can end the script it is in.
    let json = json.replace('<', "\\u003c");
    let page = include_str!("page.html")
        .replace("/*STYLE*/", include_str!("page.css"))
        .replace("/*SCRIPT*/", include_str!("page.js"));
    let (before, after) = page.split_once("/*DATA*/").expect("the page has a place");
    Ok([MARK, before, &json, after].concat())
}

/// Whether there is nothing at `path`, or a page made before.
fn is_ours(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return !path.exists();
    };
    let mut start = vec![0; MARK.len()];
    file.read_exact(&mut start).is_ok() && start == MARK.as_bytes()
}

fn open(path: &Path) {
    let mut command = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        Command::new("explorer")
    } else {
        Command::new("xdg-open")
    };
    let quiet = command.stdout(Stdio::null()).stderr(Stdio::null());
    if let Err(err) = quiet.arg(path).spawn() {
        eprintln!("couldn't open the browser ({err}): open the page yourself");
    }
}

fn run(arguments: Arguments) -> Result<(), String> {
    let path = &arguments.recording;
    let recording =
        DebugFileReader::open(path).map_err(|err| format!("{}: {err}", path.display()))?;
    if recording.format_version == 1 {
        eprintln!(
            "an old recording: who reads the topics isn't in it, nor how their values are made up"
        );
    }
    let title = path.file_name().unwrap_or_default().to_string_lossy();
    let data = data::collect(title.into_owned(), &recording, arguments.options);
    let page = page(&data)?;
    let output = arguments
        .output
        .unwrap_or_else(|| path.with_extension("html"));
    if !is_ours(&output) {
        return Err(format!(
            "{} is there already, and wasn't made by aurorus-view: choose another with --output",
            output.display()
        ));
    }
    std::fs::write(&output, &page).map_err(|err| format!("{}: {err}", output.display()))?;
    println!(
        "{} ({:.1} MB)",
        output.display(),
        page.len() as f64 / 1_000_000.0
    );
    if arguments.opens {
        open(&output);
    }
    Ok(())
}

fn main() -> ExitCode {
    let result = match parse(std::env::args().skip(1)) {
        Ok(Some(arguments)) => run(arguments),
        Ok(None) => {
            println!("{USAGE}");
            Ok(())
        }
        Err(err) => Err(format!("{err}\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(arguments: &str) -> Result<Option<Arguments>, String> {
        parse(arguments.split_whitespace().map(str::to_string))
    }

    #[test]
    fn values_are_only_there_if_asked_for() {
        let plain = parse_all("lap.debug").unwrap().unwrap();
        assert!(!plain.options.with_values && plain.opens);
        let all = parse_all("--topic-values --from 1.5 lap.debug --to 2 --no-open -o x.html");
        let all = all.unwrap().unwrap();
        assert!(all.options.with_values && !all.opens);
        assert_eq!(
            (all.options.from_us, all.options.to_us),
            (1_500_000, 2_000_000)
        );
        assert_eq!(all.output, Some("x.html".into()));
    }

    #[test]
    fn mistakes_are_told() {
        for wrong in [
            "",
            "a b",
            "--topic-value a",
            "a --from",
            "a --from -1",
            "a --from 3 --to 2",
        ] {
            assert!(parse_all(wrong).is_err(), "{wrong:?}");
        }
        assert_eq!(parse_all("a --help"), Ok(None));
    }
}
