//! Shared reading-list fixtures for voice adapter tests.

use std::path::Path;

pub(crate) const IDS: [&str; 10] = [
    "en_001", "en_002", "en_003", "en_004", "en_005", "en_006", "en_007", "en_008", "en_009",
    "en_010",
];

pub(crate) fn row(id: &str) -> Result<String, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/m0/reading-list.md");
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    text.lines()
        .find_map(|line| {
            let cells: Vec<_> = line.split('|').map(str::trim).collect();
            (cells.len() >= 3 && cells[1] == id).then(|| cells[2].to_string())
        })
        .ok_or_else(|| format!("row not found: {id}"))
}
