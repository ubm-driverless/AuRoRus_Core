//! `aurorus-view`, from the recording to the page.

use aurorus::Structure;
use aurorus::debug_format::{DebugFileWriter, TopicDetails, encode};
use std::path::Path;
use std::process::{Command, Output};

fn view(arguments: &[&str], recording: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_aurorus-view"))
        .arg("--no-open")
        .args(arguments)
        .arg(recording)
        .output()
        .unwrap()
}

#[test]
fn a_page_holds_values_only_if_asked_and_overwrites_only_pages() {
    let folder = std::env::temp_dir().join(format!("aurorus_view_{}", std::process::id()));
    let recording = folder.join("lap.debug");
    let page = folder.join("lap.html");
    let mut writer = DebugFileWriter::create(&recording, 100.0).unwrap();
    let details = TopicDetails {
        is_stream: false,
        structure: Structure::String,
    };
    writer.write_details("greeting", &details).unwrap();
    let id = writer.topic_id("greeting", "Greeter").unwrap();
    let text = "</script>ciao";
    writer.write_sample(id, 5, 1, &encode(&text)).unwrap();
    writer.flush().unwrap();

    assert!(view(&[], &recording).status.success());
    let plain = std::fs::read_to_string(&page).unwrap();
    assert!(plain.contains("greeting") && plain.contains("Greeter"));
    assert!(!plain.contains("ciao"));

    assert!(view(&["--topic-values"], &recording).status.success());
    let full = std::fs::read_to_string(&page).unwrap();
    assert!(full.contains(r"\u003c/script>ciao"));
    assert!(!full.contains("</script>ciao"));

    std::fs::write(&page, "somebody's own").unwrap();
    assert!(!view(&[], &recording).status.success());
    assert_eq!(std::fs::read_to_string(&page).unwrap(), "somebody's own");
    assert!(!view(&[], &folder.join("missing.debug")).status.success());
    std::fs::remove_dir_all(&folder).unwrap();
}
