//! Receipt data written after a complete model pack passes verification.

use crate::manifest::Pack;
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct ReceiptFile {
    pub path: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Receipt {
    pub pack_id: String,
    pub files: Vec<ReceiptFile>,
}

/// Write the receipt for a verified pack using a temporary file and rename.
pub(crate) fn write_receipt(pack: &Pack, dest: &Path, receipt: &Receipt) -> io::Result<()> {
    if receipt.pack_id != pack.id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "receipt pack mismatch",
        ));
    }
    let json = serde_json::to_vec(receipt)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let temporary = dest.join(".receipt.json.tmp");
    // An app quit between create and rename leaves this file behind, and
    // `create_new` would then fail on every later download. Only a regular file
    // is removed: anything else at this path stays and fails the write.
    if fs::symlink_metadata(&temporary).is_ok_and(|metadata| metadata.is_file()) {
        fs::remove_file(&temporary)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = file.write_all(&json).and_then(|()| file.sync_all());
    drop(file);
    let stored = written.and_then(|()| fs::rename(&temporary, dest.join(".receipt.json")));
    if stored.is_err() {
        // The first error is the one to report.
        let _ = fs::remove_file(&temporary);
    }
    stored
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "model-receipt-test-{}-{serial}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_failed_rename_leaves_no_temp_file() {
        let temp = TempDir::new();
        let pack = Pack {
            id: "test-pack",
            files: &[],
        };
        let receipt = Receipt {
            pack_id: pack.id.to_string(),
            files: Vec::new(),
        };
        let receipt_path = temp.path().join(".receipt.json");
        std::fs::create_dir(&receipt_path).unwrap();
        std::fs::write(receipt_path.join("existing"), b"keep").unwrap();

        assert!(write_receipt(&pack, temp.path(), &receipt).is_err());
        assert!(!temp.path().join(".receipt.json.tmp").exists());
    }
}
