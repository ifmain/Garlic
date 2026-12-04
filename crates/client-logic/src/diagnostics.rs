use serde_json::Value;
use std::{fs::File, io::{self, Read, Seek, SeekFrom}, path::Path};

pub const FILE: &str = "connection-events.jsonl";
pub const MAX_BYTES: u64 = 2 * 1024 * 1024;
pub const PATH_ENV: &str = "GARLIC_DIAGNOSTICS_PATH";
pub const VERSION_ENV: &str = "GARLIC_DIAGNOSTICS_VERSION";

pub fn records(path: &Path, limit: u64) -> io::Result<Vec<Value>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let limit = limit.min(MAX_BYTES);
    let offset = file.metadata()?.len().saturating_sub(limit);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    let mut lines = bytes.split_inclusive(|byte| *byte == b'\n');
    if offset != 0 { lines.next(); }
    Ok(lines.filter(|line| line.ends_with(b"\n")).filter_map(|line| serde_json::from_slice(line).ok()).collect())
}
