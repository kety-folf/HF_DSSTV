//! Guards the on-screen text against double-encoded UTF-8 ("Â·" for "·", "â€¦" for "…"),
//! which a tool that reads the source as Windows-1252 and saves it as UTF-8 leaves behind.

use std::path::Path;

/// Lead characters that UTF-8 bytes turn into when read as Windows-1252: Â (C2), Ã (C3), â€ (E2 80).
const MARKERS: [&str; 3] = ["\u{C2}", "\u{C3}", "\u{E2}\u{20AC}"];

fn scan(dir: &Path, hits: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("source dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            scan(&path, hits);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&path).expect("source is UTF-8");
            for (n, line) in text.lines().enumerate() {
                if MARKERS.iter().any(|m| line.contains(m)) {
                    hits.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
                }
            }
        }
    }
}

#[test]
fn source_text_has_no_double_encoded_characters() {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut hits = Vec::new();
    for dir in [app.join("src"), app.join("../station/src")] {
        scan(&dir, &mut hits);
    }
    assert!(hits.is_empty(), "double-encoded text (Â/Ã/â€):\n{}", hits.join("\n"));
}
