//! Owns checked model-pack transfers, redirect validation, partial-file cleanup,
//! stop arbitration, and the receipt handoff for a compiled-in pack.

use crate::{ModelError, OwnerConfirmation};
use meeting_core::egress::{EgressLog, GuardFetchError, GuardedClient, HttpFetch};
use meeting_core::policy::PrivacyPolicy;
use std::io::Write;
use std::path::Path;
use thiserror::Error;

pub const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DownloadFailure {
    #[error("the host is not allowed")]
    HostNotAllowed,
    #[error("the link does not use https")]
    NotHttps,
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("the server answered with an error")]
    ServerError,
    #[error("the file did not match its checksum")]
    ChecksumMismatch,
    #[error("the file is too large")]
    TooLarge,
    #[error("the connection failed")]
    Connection,
    #[error("a meeting is running")]
    MeetingRunning,
    #[error("the disk write failed")]
    DiskWrite,
    #[error("the download was cancelled")]
    Cancelled,
}

impl From<GuardFetchError> for DownloadFailure {
    fn from(error: GuardFetchError) -> Self {
        match error {
            GuardFetchError::HostNotAllowed => Self::HostNotAllowed,
            GuardFetchError::NotHttps => Self::NotHttps,
            GuardFetchError::MeetingRunning => Self::MeetingRunning,
            GuardFetchError::Cancelled => Self::Cancelled,
            GuardFetchError::Transport(_) => Self::Connection,
        }
    }
}

/// Download one complete table pack after its owner confirmation.
///
/// `policy_source` is queried for each request and redirect hop so policy
/// changes take effect immediately. `pack` must come from the compiled-in
/// model table; callers must not construct it from webview input.
pub fn download_pack<T, L, F>(
    entry: &crate::ModelEntry,
    pack: &crate::Pack,
    confirmation: Option<OwnerConfirmation>,
    policy_source: F,
    client: &GuardedClient<T, L>,
    dest: &Path,
    cancel: &crate::CancelToken,
) -> Result<(), ModelError>
where
    F: Fn() -> PrivacyPolicy,
    T: HttpFetch,
    L: EgressLog,
{
    if entry.pack != pack.id {
        return Err(DownloadFailure::ServerError.into());
    }
    let confirmation = confirmation.ok_or(ModelError::NotClicked)?;
    if confirmation.model_id() != entry.id {
        return Err(ModelError::ConfirmationForOtherModel {
            confirmed: confirmation.model_id().to_string(),
            wanted: entry.id.to_string(),
        });
    }
    // A meeting session blocks the whole download, also when every file is
    // already on disk and no request would reach the guard. A cancel wins.
    if policy_source().is_session_active() {
        let cause = DownloadFailure::MeetingRunning;
        return Err(stopped_or(cancel, &policy_source, cause));
    }
    ensure_safe_tree(dest, pack)?;
    crate::remove_partial_files(dest).map_err(|_| DownloadFailure::DiskWrite)?;
    remove_receipt(dest)?;

    let result =
        download_files(entry, pack, &policy_source, client, dest, cancel).and_then(|receipt| {
            // The last file check can take long, so both stops are read again.
            if cancel.is_cancelled() || policy_source().is_session_active() {
                return Err(stopped_or(
                    cancel,
                    &policy_source,
                    DownloadFailure::MeetingRunning,
                ));
            }
            ensure_safe_tree(dest, pack)?;
            crate::receipt::write_receipt(pack, dest, &receipt)
                .map_err(|_| DownloadFailure::DiskWrite.into())
        });
    if result.is_err() {
        // The download error is the one to report. A `.part` file that stays here
        // is removed at the next start of the pack, which fails if it cannot.
        let _ = crate::remove_partial_files(dest);
    }
    result
}

fn download_files<T, L, F>(
    entry: &crate::ModelEntry,
    pack: &crate::Pack,
    policy: &F,
    client: &GuardedClient<T, L>,
    dest: &Path,
    cancel: &crate::CancelToken,
) -> Result<crate::receipt::Receipt, ModelError>
where
    F: Fn() -> PrivacyPolicy,
    T: HttpFetch,
    L: EgressLog,
{
    let mut files = Vec::with_capacity(pack.files.len());
    for file in pack.files {
        if cancel.is_cancelled() {
            return Err(DownloadFailure::Cancelled.into());
        }
        let path = dest.join(file.rel_path);
        ensure_safe_path(dest, &path)?;
        let spec = crate::ModelSpec {
            id: entry.id.to_string(),
            url: file.url.to_string(),
            sha256_hex: file.sha256_hex.to_string(),
            size_cap_bytes: file.size_bytes,
        };
        if skip_checked_file(&spec, &path)? {
            files.push(receipt_file(file));
            continue;
        }
        store_file(file, &spec, policy, client, dest, cancel)?;
        files.push(receipt_file(file));
    }
    Ok(crate::receipt::Receipt {
        pack_id: pack.id.to_string(),
        files,
    })
}

fn receipt_file(file: &crate::ModelFile) -> crate::receipt::ReceiptFile {
    crate::receipt::ReceiptFile {
        path: file.rel_path.to_string(),
        size_bytes: file.size_bytes,
        sha256_hex: file.sha256_hex.to_ascii_lowercase(),
    }
}

/// The caller has checked that no part of `path` is a symlink.
fn skip_checked_file(spec: &crate::ModelSpec, path: &Path) -> Result<bool, ModelError> {
    match crate::verify(spec, &crate::Sha256Hasher, path) {
        Ok(_) => Ok(true),
        Err(ModelError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(ModelError::SizeOverCap { .. }) | Err(ModelError::ChecksumMismatch { .. }) => Ok(false),
        Err(_) => Err(DownloadFailure::DiskWrite.into()),
    }
}

fn store_file<T, L, F>(
    file: &crate::ModelFile,
    spec: &crate::ModelSpec,
    policy: &F,
    client: &GuardedClient<T, L>,
    dest: &Path,
    cancel: &crate::CancelToken,
) -> Result<(), ModelError>
where
    F: Fn() -> PrivacyPolicy,
    T: HttpFetch,
    L: EgressLog,
{
    let path = dest.join(file.rel_path);
    ensure_safe_path(dest, &path)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| DownloadFailure::DiskWrite)?;
    }
    let part_path = part_path(&path);
    ensure_no_link(&part_path)?;
    let mut response = fetch_file(file.url, policy, client, cancel)?;
    if response
        .content_encoding
        .as_deref()
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity"))
    {
        return Err(DownloadFailure::ServerError.into());
    }
    let outcome = stream_body(
        &mut response.body,
        &part_path,
        file.size_bytes,
        policy,
        cancel,
    );
    outcome?;
    ensure_safe_path(dest, &path)?;
    match crate::verify(spec, &crate::Sha256Hasher, &part_path) {
        Ok(_) => (),
        Err(ModelError::SizeOverCap { .. }) => return Err(DownloadFailure::TooLarge.into()),
        Err(ModelError::ChecksumMismatch { .. }) => {
            return Err(DownloadFailure::ChecksumMismatch.into())
        }
        Err(_) => return Err(DownloadFailure::DiskWrite.into()),
    }
    std::fs::rename(&part_path, &path).map_err(|_| DownloadFailure::DiskWrite)?;
    Ok(())
}

fn stream_body<F>(
    body: &mut dyn std::io::Read,
    part_path: &Path,
    cap: u64,
    policy: &F,
    cancel: &crate::CancelToken,
) -> Result<(), ModelError>
where
    F: Fn() -> PrivacyPolicy,
{
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part_path)
        .map_err(|_| DownloadFailure::DiskWrite)?;
    let mut buffer = [0u8; 65_536];
    let mut received = 0u64;
    loop {
        if cancel.is_cancelled() {
            return Err(DownloadFailure::Cancelled.into());
        }
        let capacity = buffer
            .len()
            .min(cap.saturating_sub(received).saturating_add(1) as usize);
        let count = match body.read(&mut buffer[..capacity]) {
            Ok(count) => count,
            Err(_) => return Err(stopped_or(cancel, policy, DownloadFailure::Connection)),
        };
        if count == 0 {
            break;
        }
        received += count as u64;
        if received > cap {
            return Err(stopped_or(cancel, policy, DownloadFailure::TooLarge));
        }
        file.write_all(&buffer[..count])
            .map_err(|_| DownloadFailure::DiskWrite)?;
    }
    if received < cap {
        return Err(stopped_or(cancel, policy, DownloadFailure::Connection));
    }
    file.sync_all().map_err(|_| DownloadFailure::DiskWrite)?;
    Ok(())
}

fn ensure_safe_tree(dest: &Path, pack: &crate::Pack) -> Result<(), ModelError> {
    ensure_no_link(dest)?;
    if dest.exists() {
        inspect_tree(dest)?;
    }
    for file in pack.files {
        let target = dest.join(file.rel_path);
        ensure_safe_path(dest, &target)?;
        ensure_no_link(&part_path(&target))?;
    }
    ensure_no_link(&dest.join(".receipt.json"))?;
    ensure_no_link(&dest.join(".receipt.json.tmp"))?;
    Ok(())
}

fn ensure_safe_path(root: &Path, target: &Path) -> Result<(), ModelError> {
    ensure_no_link(root)?;
    let relative = target
        .strip_prefix(root)
        .map_err(|_| DownloadFailure::DiskWrite)?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component);
        ensure_no_link(&current)?;
    }
    Ok(())
}

fn inspect_tree(path: &Path) -> Result<(), ModelError> {
    ensure_no_link(path)?;
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
        for entry in std::fs::read_dir(path).map_err(|_| DownloadFailure::DiskWrite)? {
            inspect_tree(&entry.map_err(|_| DownloadFailure::DiskWrite)?.path())?;
        }
    }
    Ok(())
}

fn is_symlink(path: &Path) -> Result<bool, ModelError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_symlink()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(DownloadFailure::DiskWrite.into()),
    }
}

fn ensure_no_link(path: &Path) -> Result<(), ModelError> {
    if is_symlink(path)? {
        return Err(DownloadFailure::DiskWrite.into());
    }
    Ok(())
}

fn part_path(path: &Path) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".part");
    name.into()
}

fn remove_receipt(dest: &Path) -> Result<(), ModelError> {
    match std::fs::remove_file(dest.join(".receipt.json")) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(DownloadFailure::DiskWrite.into()),
    }
}

fn stopped_or<F>(cancel: &crate::CancelToken, policy: &F, cause: DownloadFailure) -> ModelError
where
    F: Fn() -> PrivacyPolicy + ?Sized,
{
    if cancel.is_cancelled() {
        DownloadFailure::Cancelled.into()
    } else if policy().is_session_active() {
        DownloadFailure::MeetingRunning.into()
    } else {
        cause.into()
    }
}

fn fetch_file<'a, T, L, F>(
    start_url: &str,
    policy_source: &'a F,
    client: &'a GuardedClient<T, L>,
    cancel: &crate::CancelToken,
) -> Result<meeting_core::egress::FetchResponse<'a>, ModelError>
where
    F: Fn() -> PrivacyPolicy,
    T: HttpFetch,
    L: EgressLog,
{
    let mut url = start_url.to_string();
    let mut redirects = 0;
    loop {
        let mut response = match client.fetch(policy_source, &|| cancel.is_cancelled(), &url) {
            Ok(response) => response,
            Err(error) => {
                let cause = DownloadFailure::from(error);
                return Err(stopped_or(cancel, policy_source, cause));
            }
        };
        if response.status == 200 {
            return Ok(response);
        }
        if !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            return Err(DownloadFailure::ServerError.into());
        }
        let Some(location) = response.location.take() else {
            return Err(DownloadFailure::ServerError.into());
        };
        if redirects == MAX_REDIRECTS {
            return Err(DownloadFailure::TooManyRedirects.into());
        }
        url = resolve_location(&url, &location)?;
        redirects += 1;
    }
}

fn resolve_location(current_url: &str, location: &str) -> Result<String, ModelError> {
    if location.starts_with("https://") || location.starts_with("http://") {
        return Ok(location.to_string());
    }
    if let Some(authority) = current_url.strip_prefix("https://") {
        let host_end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
        let host = &authority[..host_end];
        if let Some(target) = location.strip_prefix("//") {
            if target.is_empty() || target.starts_with('/') {
                return Err(DownloadFailure::ServerError.into());
            }
            return Ok(format!("https:{location}"));
        }
        if location.starts_with('/') {
            return Ok(format!("https://{host}{location}"));
        }
    }
    Err(DownloadFailure::ServerError.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{ModelEntry, ModelFile, Pack};
    use diagnostics::LogEvent;
    use meeting_core::egress::{EgressLog, GuardedClient};
    use meeting_core::egress::{FetchError, FetchRequest, FetchedResponse, Permit};
    use meeting_core::policy::PrivacyPolicy;
    use std::sync::{Arc, Mutex};

    struct SharedCell<T>(Mutex<T>);
    impl<T: Copy> SharedCell<T> {
        fn new(value: T) -> Self {
            Self(Mutex::new(value))
        }
        fn get(&self) -> T {
            *self.0.lock().unwrap()
        }
        fn set(&self, value: T) {
            *self.0.lock().unwrap() = value;
        }
    }
    use std::collections::VecDeque;
    use std::io::{self, Read};
    use std::path::{Path, PathBuf};

    const SHA_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const SHA_ABCD: &str = "88d4266fd4e6338d13b845fcf289579d209c897823b9217da3e161936f031589";
    const FILES: &[ModelFile] = &[ModelFile {
        rel_path: "weights.bin",
        url: "https://allowed.example.com/weights.bin",
        sha256_hex: SHA_ABC,
        size_bytes: 3,
    }];
    const PACK: Pack = Pack {
        id: "test-pack",
        files: FILES,
    };
    const ENTRY: ModelEntry = ModelEntry {
        id: "fixture",
        name: "Fixture model",
        licence: "Test licence",
        non_commercial: false,
        pack: "test-pack",
    };
    static TWO_FILES: &[ModelFile] = &[
        ModelFile {
            rel_path: "ready.bin",
            url: "https://allowed.example.com/ready.bin",
            sha256_hex: SHA_ABC,
            size_bytes: 3,
        },
        ModelFile {
            rel_path: "weights.bin",
            url: "https://allowed.example.com/weights.bin",
            sha256_hex: SHA_ABC,
            size_bytes: 3,
        },
    ];
    static TWO_PACK: Pack = Pack {
        id: "two-pack",
        files: TWO_FILES,
    };
    static NESTED_FILES: &[ModelFile] = &[ModelFile {
        rel_path: "sub/weights.bin",
        url: "https://allowed.example.com/weights.bin",
        sha256_hex: SHA_ABC,
        size_bytes: 3,
    }];
    static NESTED_PACK: Pack = Pack {
        id: "nested-pack",
        files: NESTED_FILES,
    };
    static OVER_FILES: &[ModelFile] = &[ModelFile {
        rel_path: "weights.bin",
        url: "https://allowed.example.com/weights.bin",
        sha256_hex: SHA_ABC,
        size_bytes: 3,
    }];
    static OVER_PACK: Pack = Pack {
        id: "over-pack",
        files: OVER_FILES,
    };
    static SHORT_FILES: &[ModelFile] = &[ModelFile {
        rel_path: "weights.bin",
        url: "https://allowed.example.com/weights.bin",
        sha256_hex: SHA_ABCD,
        size_bytes: 4,
    }];
    static SHORT_PACK: Pack = Pack {
        id: "short-pack",
        files: SHORT_FILES,
    };
    static LARGE_FILES: &[ModelFile] = &[ModelFile {
        rel_path: "large.bin",
        url: "https://allowed.example.com/large.bin",
        sha256_hex: SHA_ABC,
        size_bytes: 70_000,
    }];
    static LARGE_PACK: Pack = Pack {
        id: "large-pack",
        files: LARGE_FILES,
    };

    #[derive(Clone)]
    struct Reply {
        status: u16,
        location: Option<&'static str>,
        content_encoding: Option<&'static str>,
        body: Vec<u8>,
    }

    struct FakeFetch {
        replies: Arc<Mutex<VecDeque<Reply>>>,
        calls: Arc<Mutex<Vec<String>>>,
        requests: Arc<Mutex<Vec<FetchRequest>>>,
        on_call: Option<Arc<dyn Fn(usize) + Send + Sync>>,
        on_read: Option<Arc<dyn Fn() + Send + Sync>>,
        read_error: Option<io::ErrorKind>,
        transport_error: Option<FetchError>,
        blocked: Option<Arc<BlockedCall>>,
        on_body_drop: Option<Arc<dyn Fn() + Send + Sync>>,
        max_read_buffer: Arc<SharedCell<usize>>,
        bytes_read: Arc<SharedCell<usize>>,
    }

    impl Clone for FakeFetch {
        fn clone(&self) -> Self {
            Self {
                replies: self.replies.clone(),
                calls: self.calls.clone(),
                requests: self.requests.clone(),
                on_call: self.on_call.clone(),
                on_read: self.on_read.clone(),
                read_error: self.read_error,
                transport_error: self.transport_error,
                blocked: self.blocked.clone(),
                on_body_drop: self.on_body_drop.clone(),
                max_read_buffer: self.max_read_buffer.clone(),
                bytes_read: self.bytes_read.clone(),
            }
        }
    }

    impl FakeFetch {
        fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies.into_iter().collect())),
                calls: Arc::new(Mutex::new(Vec::new())),
                requests: Arc::new(Mutex::new(Vec::new())),
                on_call: None,
                on_read: None,
                read_error: None,
                transport_error: None,
                blocked: None,
                on_body_drop: None,
                max_read_buffer: Arc::new(SharedCell::new(0)),
                bytes_read: Arc::new(SharedCell::new(0)),
            }
        }

        fn with_callback(mut self, callback: impl Fn(usize) + Send + Sync + 'static) -> Self {
            self.on_call = Some(Arc::new(callback));
            self
        }

        fn with_read_callback(mut self, callback: impl Fn() + Send + Sync + 'static) -> Self {
            self.on_read = Some(Arc::new(callback));
            self
        }

        fn with_read_error(mut self, kind: io::ErrorKind) -> Self {
            self.read_error = Some(kind);
            self
        }

        fn with_transport_error(mut self, error: FetchError) -> Self {
            self.transport_error = Some(error);
            self
        }

        fn with_blocked_call(mut self, blocked: Arc<BlockedCall>) -> Self {
            self.blocked = Some(blocked);
            self
        }

        /// Runs when the caller drops a response body, after it has the response.
        fn with_body_drop_callback(mut self, callback: impl Fn() + Send + Sync + 'static) -> Self {
            self.on_body_drop = Some(Arc::new(callback));
            self
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn requests(&self) -> Vec<FetchRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn max_read_buffer(&self) -> usize {
            self.max_read_buffer.get()
        }
    }

    #[derive(Clone, Default)]
    struct TestLog(Arc<Mutex<Vec<LogEvent>>>);

    impl EgressLog for TestLog {
        fn record(&self, event: LogEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    impl HttpFetch for FakeFetch {
        fn get(
            &self,
            _permit: &Permit,
            request: &FetchRequest,
        ) -> Result<FetchedResponse, FetchError> {
            let mut calls = self.calls.lock().unwrap();
            calls.push(request.url.clone());
            self.requests.lock().unwrap().push(request.clone());
            if let Some(callback) = &self.on_call {
                callback(calls.len());
            }
            if let Some(blocked) = &self.blocked {
                blocked.wait_for_release();
                return Err(FetchError::Connection);
            }
            if let Some(error) = self.transport_error {
                return Err(error);
            }
            let reply = self.replies.lock().unwrap().pop_front().unwrap_or(Reply {
                status: 200,
                location: None,
                content_encoding: None,
                body: b"abc".to_vec(),
            });
            Ok(FetchedResponse {
                status: reply.status,
                location: reply.location.map(str::to_owned),
                content_encoding: reply.content_encoding.map(str::to_owned),
                body: Box::new(ObservedReader {
                    inner: io::Cursor::new(reply.body),
                    callback: self.on_read.clone(),
                    error_kind: self.read_error,
                    error_returned: false,
                    max_read_buffer: self.max_read_buffer.clone(),
                    bytes_read: self.bytes_read.clone(),
                    on_drop: self.on_body_drop.clone(),
                }),
            })
        }
    }

    struct BlockedCall {
        state: Mutex<(bool, bool)>,
        changed: std::sync::Condvar,
    }

    impl BlockedCall {
        fn new() -> Self {
            Self {
                state: Mutex::new((false, false)),
                changed: std::sync::Condvar::new(),
            }
        }

        fn wait_for_release(&self) {
            let mut state = self.state.lock().unwrap();
            state.0 = true;
            self.changed.notify_all();
            let _ = self
                .changed
                .wait_timeout_while(state, std::time::Duration::from_secs(5), |state| !state.1)
                .unwrap();
        }

        fn wait_until_entered(&self) {
            let state = self.state.lock().unwrap();
            let (state, timeout) = self
                .changed
                .wait_timeout_while(state, std::time::Duration::from_secs(5), |state| !state.0)
                .unwrap();
            assert!(state.0, "the fake transport did not begin its blocked call");
            assert!(!timeout.timed_out() || state.0);
        }

        fn release(&self) {
            self.state.lock().unwrap().1 = true;
            self.changed.notify_all();
        }
    }

    struct ObservedReader {
        inner: io::Cursor<Vec<u8>>,
        callback: Option<Arc<dyn Fn() + Send + Sync>>,
        error_kind: Option<io::ErrorKind>,
        error_returned: bool,
        max_read_buffer: Arc<SharedCell<usize>>,
        bytes_read: Arc<SharedCell<usize>>,
        on_drop: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl Drop for ObservedReader {
        fn drop(&mut self) {
            if let Some(callback) = &self.on_drop {
                callback();
            }
        }
    }

    impl Read for ObservedReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.max_read_buffer
                .set(self.max_read_buffer.get().max(buffer.len()));
            if let Some(callback) = &self.callback {
                callback();
            }
            if !self.error_returned {
                if let Some(kind) = self.error_kind {
                    self.error_returned = true;
                    return Err(io::Error::new(kind, "scripted body failure"));
                }
            }
            let count = self.inner.read(buffer)?;
            self.bytes_read.set(self.bytes_read.get() + count);
            Ok(count)
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("model-pack-test-{}-{serial}", std::process::id()));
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

    fn policy() -> PrivacyPolicy {
        let mut policy = PrivacyPolicy::local_only();
        policy.allow_model_host("allowed.example.com").unwrap();
        policy.allow_model_host("second.example.net").unwrap();
        policy
    }

    fn reply(status: u16, location: Option<&'static str>) -> Reply {
        Reply {
            status,
            location,
            content_encoding: None,
            body: b"abc".to_vec(),
        }
    }

    fn client(fetch: FakeFetch) -> (GuardedClient<FakeFetch, TestLog>, TestLog) {
        let log = TestLog::default();
        (GuardedClient::new(fetch, log.clone()), log)
    }

    fn run(
        pack: &Pack,
        fetch: &FakeFetch,
        dest: &Path,
        policy: impl Fn() -> PrivacyPolicy,
    ) -> Result<(), ModelError> {
        let (guard, _) = client(fetch.clone());
        let entry = entry_for_test_pack(pack);
        download_pack(
            entry,
            pack,
            Some(crate::confirmation_for_tests(entry.id)),
            policy,
            &guard,
            dest,
            &crate::CancelToken::default(),
        )
    }

    fn run_with_confirmation(
        confirmation: Option<OwnerConfirmation>,
        fetch: &FakeFetch,
        dest: &Path,
    ) -> Result<(), ModelError> {
        let (guard, _) = client(fetch.clone());
        download_pack(
            &ENTRY,
            &PACK,
            confirmation,
            policy,
            &guard,
            dest,
            &crate::CancelToken::default(),
        )
    }

    fn assert_download_state_unchanged(temp: &TempDir, fetch: &FakeFetch) {
        assert!(fetch.calls().is_empty());
        assert_eq!(
            std::fs::read(temp.path().join("weights.bin")).unwrap(),
            b"keep"
        );
        assert_eq!(
            std::fs::read(temp.path().join("weights.bin.part")).unwrap(),
            b"partial"
        );
        assert_eq!(
            std::fs::read(temp.path().join(".receipt.json")).unwrap(),
            b"prior receipt"
        );
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 3);
    }

    fn entry_for_test_pack(pack: &Pack) -> &'static ModelEntry {
        static HTTP_ENTRY: ModelEntry = ModelEntry {
            id: "fixture-http",
            name: "Fixture model",
            licence: "Test licence",
            non_commercial: false,
            pack: "http-pack",
        };
        static OTHER_ENTRY: ModelEntry = ModelEntry {
            id: "fixture-other",
            name: "Fixture model",
            licence: "Test licence",
            non_commercial: false,
            pack: "other-pack",
        };
        static TWO_ENTRY: ModelEntry = ModelEntry {
            id: "fixture",
            name: "Fixture model",
            licence: "Test licence",
            non_commercial: false,
            pack: "two-pack",
        };
        static NESTED_ENTRY: ModelEntry = ModelEntry {
            id: "fixture",
            name: "Fixture model",
            licence: "Test licence",
            non_commercial: false,
            pack: "nested-pack",
        };
        static OVER_ENTRY: ModelEntry = ModelEntry {
            id: "fixture",
            name: "Fixture model",
            licence: "Test licence",
            non_commercial: false,
            pack: "over-pack",
        };
        static SHORT_ENTRY: ModelEntry = ModelEntry {
            id: "fixture",
            name: "Fixture model",
            licence: "Test licence",
            non_commercial: false,
            pack: "short-pack",
        };
        static LARGE_ENTRY: ModelEntry = ModelEntry {
            id: "fixture",
            name: "Fixture model",
            licence: "Test licence",
            non_commercial: false,
            pack: "large-pack",
        };
        match pack.id {
            "http-pack" => &HTTP_ENTRY,
            "other-pack" => &OTHER_ENTRY,
            "two-pack" => &TWO_ENTRY,
            "nested-pack" => &NESTED_ENTRY,
            "over-pack" => &OVER_ENTRY,
            "short-pack" => &SHORT_ENTRY,
            "large-pack" => &LARGE_ENTRY,
            _ => &ENTRY,
        }
    }

    fn assert_cause(result: Result<(), ModelError>, expected: &str) {
        assert_eq!(
            result.err().map(|err| err.to_string()).as_deref(),
            Some(expected)
        );
    }

    fn pack_for_url(url: &'static str) -> Pack {
        // The backing file is static so this fixture never alters manifest.rs.
        static HTTP_FILES: &[ModelFile] = &[ModelFile {
            rel_path: "weights.bin",
            url: "http://allowed.example.com/weights.bin",
            sha256_hex: SHA_ABC,
            size_bytes: 3,
        }];
        static HTTP_PACK: Pack = Pack {
            id: "http-pack",
            files: HTTP_FILES,
        };
        static OTHER_FILES: &[ModelFile] = &[ModelFile {
            rel_path: "weights.bin",
            url: "https://allowed.example.com/weights.bin",
            sha256_hex: SHA_ABC,
            size_bytes: 3,
        }];
        static OTHER_PACK: Pack = Pack {
            id: "other-pack",
            files: OTHER_FILES,
        };
        if url.starts_with("http://") {
            HTTP_PACK
        } else {
            OTHER_PACK
        }
    }

    #[test]
    fn a_full_pack_is_stored_with_a_receipt() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([reply(200, None)]);
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(
            result.is_ok(),
            "a verified pack should download: {result:?}"
        );
        assert_eq!(
            std::fs::read(temp.path().join("weights.bin")).unwrap(),
            b"abc"
        );
        assert!(temp.path().join(".receipt.json").is_file());
        let receipt = std::fs::read_to_string(temp.path().join(".receipt.json")).unwrap();
        assert!(receipt.contains("weights.bin"));
        assert!(receipt.contains("\"size_bytes\":3"));
        assert!(receipt.contains(SHA_ABC));
    }

    #[test]
    fn an_unconfirmed_download_makes_no_request() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join("weights.bin"), b"keep").unwrap();
        std::fs::write(temp.path().join("weights.bin.part"), b"partial").unwrap();
        std::fs::write(temp.path().join(".receipt.json"), b"prior receipt").unwrap();
        let fetch = FakeFetch::new([reply(200, None)]);

        assert!(matches!(
            run_with_confirmation(None, &fetch, temp.path()),
            Err(ModelError::NotClicked)
        ));
        assert_download_state_unchanged(&temp, &fetch);
    }

    #[test]
    fn a_confirmation_for_another_model_makes_no_request() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join("weights.bin"), b"keep").unwrap();
        std::fs::write(temp.path().join("weights.bin.part"), b"partial").unwrap();
        std::fs::write(temp.path().join(".receipt.json"), b"prior receipt").unwrap();
        let fetch = FakeFetch::new([reply(200, None)]);

        assert!(matches!(
            run_with_confirmation(
                Some(crate::confirmation_for_tests("other-model")),
                &fetch,
                temp.path(),
            ),
            Err(ModelError::ConfirmationForOtherModel { .. })
        ));
        assert_download_state_unchanged(&temp, &fetch);
    }

    #[test]
    fn a_file_appears_only_after_its_check() {
        let temp = TempDir::new();
        let saw_part_before_final = Arc::new(SharedCell::new(false));
        let observed = saw_part_before_final.clone();
        let path = temp.path().to_path_buf();
        let fetch = FakeFetch::new([reply(200, None)]).with_read_callback(move || {
            observed
                .set(path.join("weights.bin.part").is_file() && !path.join("weights.bin").exists());
        });
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(
            result.is_ok(),
            "the checked file should be stored: {result:?}"
        );
        assert_eq!(fetch.calls(), [FILES[0].url]);
        assert!(
            saw_part_before_final.get(),
            "bytes were not staged in .part before the final path appeared"
        );
        assert!(!temp.path().join("weights.bin.part").exists());
        assert_eq!(
            std::fs::read(temp.path().join("weights.bin")).unwrap(),
            b"abc"
        );
    }

    #[test]
    fn only_table_urls_are_requested() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([reply(200, None)]);
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(
            result.is_ok(),
            "the pack download should finish: {result:?}"
        );
        assert!(fetch
            .calls()
            .iter()
            .all(|url| PACK.files.iter().any(|file| file.url == url)));
    }

    #[test]
    fn matching_files_are_not_requested() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join("weights.bin"), b"abc").unwrap();
        let fetch = FakeFetch::new([]);
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(
            result.is_ok(),
            "a matching file should be skipped: {result:?}"
        );
        assert!(fetch.calls().is_empty(), "a matching file was requested");
    }

    #[test]
    fn a_meeting_during_checked_files_prevents_the_receipt() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join("ready.bin"), b"abc").unwrap();
        std::fs::write(temp.path().join("weights.bin"), b"abc").unwrap();
        let fetch = FakeFetch::new([]);
        let reads = Arc::new(SharedCell::new(0usize));
        let policy_reads = reads.clone();
        let result = run(&TWO_PACK, &fetch, temp.path(), move || {
            let count = policy_reads.get() + 1;
            policy_reads.set(count);
            let mut current = policy();
            if count > 1 {
                current.set_session_status(meeting_core::protocol::SessionStatus::Running);
            }
            current
        });

        assert_cause(result, "a meeting is running");
        assert_eq!(
            reads.get(),
            3,
            "the current policy is re-read before receipt"
        );
        assert!(fetch.calls().is_empty());
        assert_eq!(
            std::fs::read(temp.path().join("ready.bin")).unwrap(),
            b"abc"
        );
        assert_eq!(
            std::fs::read(temp.path().join("weights.bin")).unwrap(),
            b"abc"
        );
        assert!(!temp.path().join(".receipt.json").exists());
    }

    #[test]
    fn a_cancel_after_the_last_file_prevents_the_receipt() {
        let temp = TempDir::new();
        let cancel = crate::CancelToken::default();
        let cancel_at_drop = cancel.clone();
        // The only body is dropped after its file is stored.
        let fetch = FakeFetch::new([reply(200, None)])
            .with_body_drop_callback(move || cancel_at_drop.cancel());
        let (guard, _) = client(fetch);

        let result = download_pack(
            &ENTRY,
            &PACK,
            Some(crate::confirmation_for_tests("fixture")),
            policy,
            &guard,
            temp.path(),
            &cancel,
        );

        assert_cause(result, "the download was cancelled");
        assert_eq!(
            std::fs::read(temp.path().join("weights.bin")).unwrap(),
            b"abc"
        );
        assert!(!temp.path().join(".receipt.json").exists());
    }

    #[test]
    fn a_wrong_file_is_fetched_again() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join("weights.bin"), b"old").unwrap();
        let fetch = FakeFetch::new([reply(200, None)]);
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(
            result.is_ok(),
            "a wrong file should be replaced: {result:?}"
        );
        assert_eq!(fetch.calls(), [FILES[0].url]);
        assert_eq!(
            std::fs::read(temp.path().join("weights.bin")).unwrap(),
            b"abc"
        );
    }

    #[test]
    fn shorter_and_longer_files_are_fetched_again() {
        for existing in [b"ab".as_slice(), b"abcd".as_slice()] {
            let temp = TempDir::new();
            std::fs::write(temp.path().join("weights.bin"), existing).unwrap();
            let fetch = FakeFetch::new([reply(200, None)]);

            let result = run(&PACK, &fetch, temp.path(), policy);

            assert!(
                result.is_ok(),
                "wrong-size file {existing:?} should be replaced: {result:?}"
            );
            assert_eq!(fetch.calls(), [FILES[0].url], "existing file {existing:?}");
            assert_eq!(
                std::fs::read(temp.path().join("weights.bin")).unwrap(),
                b"abc",
                "existing file {existing:?}"
            );
        }
    }

    #[test]
    fn the_old_receipt_goes_first() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join(".receipt.json"), b"old receipt").unwrap();
        std::fs::write(temp.path().join("weights.bin"), b"old").unwrap();
        let receipt_was_gone_before_request = Arc::new(SharedCell::new(false));
        let observed = receipt_was_gone_before_request.clone();
        let path = temp.path().to_path_buf();
        let fetch = FakeFetch::new([reply(200, None)]).with_callback(move |_| {
            observed.set(!path.join(".receipt.json").exists());
        });
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(result.is_ok(), "the pack should finish: {result:?}");
        assert!(
            receipt_was_gone_before_request.get(),
            "the old receipt survived until a file changed"
        );
    }

    #[test]
    fn old_part_files_are_removed() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join("stale.part"), b"partial").unwrap();
        let fetch = FakeFetch::new([reply(200, None)]);
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(result.is_ok(), "the pack should finish: {result:?}");
        assert!(
            !temp.path().join("stale.part").exists(),
            "stale partial file remains"
        );
    }

    #[test]
    fn a_stale_receipt_temp_file_does_not_block_a_download() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join(".receipt.json.tmp"), b"stale receipt").unwrap();
        let fetch = FakeFetch::new([reply(200, None)]);

        let result = run(&PACK, &fetch, temp.path(), policy);

        assert!(result.is_ok(), "{result:?}");
        assert!(temp.path().join(".receipt.json").exists());
        assert!(!temp.path().join(".receipt.json.tmp").exists());
    }

    #[test]
    fn plain_http_start_makes_no_request() {
        let temp = TempDir::new();
        let pack = pack_for_url("http://allowed.example.com/weights.bin");
        let fetch = FakeFetch::new([]);
        let result = run(&pack, &fetch, temp.path(), policy);
        assert_cause(result, "the link does not use https");
        assert!(fetch.calls().is_empty());
        assert!(!temp.path().join("weights.bin.part").exists());
    }

    #[test]
    fn a_redirect_off_the_list_fails_with_one_net01() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([reply(302, Some("https://outside.example.org/file"))]);
        let (guard, log) = client(fetch.clone());
        let result = download_pack(
            &ENTRY,
            &PACK,
            Some(crate::confirmation_for_tests("fixture")),
            policy,
            &guard,
            temp.path(),
            &crate::CancelToken::default(),
        );
        assert_cause(result, "the host is not allowed");
        assert_eq!(fetch.calls(), [FILES[0].url]);
        assert_eq!(log.0.lock().unwrap().len(), 1);
        assert_eq!(log.0.lock().unwrap()[0].code(), Some("NET-01"));
        assert!(!temp.path().join("weights.bin.part").exists());
    }

    #[test]
    fn each_redirect_status_is_followed() {
        for status in [301, 302, 303, 307, 308] {
            let temp = TempDir::new();
            let fetch = FakeFetch::new([
                reply(status, Some("https://second.example.net/final")),
                reply(200, None),
            ]);
            let result = run(&PACK, &fetch, temp.path(), policy);
            assert!(result.is_ok(), "status {status}: {result:?}");
            assert_eq!(
                fetch.calls(),
                [FILES[0].url, "https://second.example.net/final"]
            );

            let bad_temp = TempDir::new();
            let bad_fetch = FakeFetch::new([
                reply(status, Some("https://second.example.net/final")),
                Reply {
                    body: b"xyz".to_vec(),
                    ..reply(200, None)
                },
            ]);
            let bad_result = run(&PACK, &bad_fetch, bad_temp.path(), policy);
            assert_cause(bad_result, "the file did not match its checksum");
            assert!(!bad_temp.path().join("weights.bin").exists());
        }
    }

    #[test]
    fn path_and_scheme_relative_targets_resolve() {
        for (location, expected) in [
            ("/new", "https://allowed.example.com/new"),
            ("//second.example.net/new", "https://second.example.net/new"),
        ] {
            let temp = TempDir::new();
            let fetch = FakeFetch::new([reply(302, Some(location)), reply(200, None)]);
            let result = run(&PACK, &fetch, temp.path(), policy);
            assert!(result.is_ok(), "{location}: {result:?}");
            assert_eq!(fetch.calls().get(1).map(String::as_str), Some(expected));
        }
    }

    #[test]
    fn a_relative_target_resolves_against_the_answer_that_sent_it() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([
            reply(302, Some("https://second.example.net/first")),
            reply(302, Some("/second")),
            reply(200, None),
        ]);
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            fetch.calls().get(2).map(String::as_str),
            Some("https://second.example.net/second")
        );
    }

    #[test]
    fn other_targets_are_refused() {
        let temp = TempDir::new();
        for location in [
            "https://user@allowed.example.com/path",
            "https://allowed.example.com:443/path",
            "relative/path",
            "ftp://allowed.example.com/path",
            "",
        ] {
            let fetch = FakeFetch::new([reply(302, Some(location)), reply(200, None)]);
            let (guard, log) = client(fetch.clone());
            let result = download_pack(
                &ENTRY,
                &PACK,
                Some(crate::confirmation_for_tests("fixture")),
                policy,
                &guard,
                temp.path(),
                &crate::CancelToken::default(),
            );
            let expected = if location.contains('@') || location.contains(":443") {
                "the host is not allowed"
            } else {
                "the server answered with an error"
            };
            assert_cause(result, expected);
            if expected == "the host is not allowed" {
                assert_eq!(
                    log.0.lock().unwrap().len(),
                    1,
                    "{location}: one refusal event"
                );
                assert_eq!(
                    log.0.lock().unwrap()[0].code(),
                    Some("NET-01"),
                    "{location}"
                );
            } else {
                assert!(
                    log.0.lock().unwrap().is_empty(),
                    "{location}: not an egress refusal"
                );
            }
        }
    }

    #[test]
    fn redirect_authority_spoofing_is_refused() {
        for location in [
            "https://allowed.example.com@evil.example.org/file",
            "https://allowed.example.com.evil.example.org/file",
            "https://allowed.example.com%2F@evil.example.org/file",
        ] {
            let temp = TempDir::new();
            let fetch = FakeFetch::new([reply(302, Some(location)), reply(200, None)]);
            let (guard, log) = client(fetch.clone());
            let result = download_pack(
                &ENTRY,
                &PACK,
                Some(crate::confirmation_for_tests("fixture")),
                policy,
                &guard,
                temp.path(),
                &crate::CancelToken::default(),
            );
            assert_cause(result, "the host is not allowed");
            assert_eq!(fetch.calls(), [FILES[0].url], "{location}");
            assert_eq!(log.0.lock().unwrap().len(), 1, "{location}");
            assert_eq!(
                log.0.lock().unwrap()[0].code(),
                Some("NET-01"),
                "{location}"
            );
        }
    }

    #[test]
    fn a_redirect_to_http_fails_without_net01() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([reply(302, Some("http://allowed.example.com/path"))]);
        let (guard, log) = client(fetch.clone());
        let result = download_pack(
            &ENTRY,
            &PACK,
            Some(crate::confirmation_for_tests("fixture")),
            policy,
            &guard,
            temp.path(),
            &crate::CancelToken::default(),
        );
        assert_cause(result, "the link does not use https");
        assert_eq!(fetch.calls(), [FILES[0].url]);
        assert!(
            log.0.lock().unwrap().is_empty(),
            "plain http must not log NET-01"
        );
    }

    #[test]
    fn five_redirects_pass() {
        let temp = TempDir::new();
        let mut replies = Vec::new();
        for _ in 0..5 {
            replies.push(reply(302, Some("https://second.example.net/next")));
        }
        replies.push(reply(200, None));
        let fetch = FakeFetch::new(replies);
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(result.is_ok(), "five redirects should pass: {result:?}");
        assert_eq!(fetch.calls().len(), 6);
    }

    #[test]
    fn six_redirects_fail() {
        let temp = TempDir::new();
        let mut replies = Vec::new();
        for _ in 0..6 {
            replies.push(reply(302, Some("https://second.example.net/next")));
        }
        let fetch = FakeFetch::new(replies);
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert_cause(result, "too many redirects");
        assert_eq!(fetch.calls().len(), 6, "a seventh request must not be sent");
    }

    #[test]
    fn a_host_revoked_between_hops_is_refused() {
        let temp = TempDir::new();
        let shared_policy = Arc::new(Mutex::new(policy()));
        let callback_policy = shared_policy.clone();
        let fetch = FakeFetch::new([reply(302, Some("https://second.example.net/next"))])
            .with_callback(move |call| {
                if call == 1 {
                    callback_policy
                        .lock()
                        .unwrap()
                        .revoke_model_host("second.example.net");
                }
            });
        let (guard, log) = client(fetch.clone());
        let result = download_pack(
            &ENTRY,
            &PACK,
            Some(crate::confirmation_for_tests("fixture")),
            move || shared_policy.lock().unwrap().clone(),
            &guard,
            temp.path(),
            &crate::CancelToken::default(),
        );
        assert_cause(result, "the host is not allowed");
        assert_eq!(fetch.calls(), [FILES[0].url]);
        assert_eq!(log.0.lock().unwrap().len(), 1);
        assert_eq!(log.0.lock().unwrap()[0].code(), Some("NET-01"));
    }

    #[test]
    fn a_wrong_hash_removes_the_file() {
        let temp = TempDir::new();
        let bad = FakeFetch::new([Reply {
            body: b"xyz".to_vec(),
            ..reply(200, None)
        }]);
        let result = run(&PACK, &bad, temp.path(), policy);
        assert_cause(result, "the file did not match its checksum");
        assert!(!temp.path().join("weights.bin").exists());
        assert!(!temp.path().join("weights.bin.part").exists());
        assert!(!temp.path().join(".receipt.json").exists());
    }

    #[test]
    fn one_byte_over_stops() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([Reply {
            body: b"abcdefghij".to_vec(),
            ..reply(200, None)
        }]);
        let result = run(&OVER_PACK, &fetch, temp.path(), policy);
        assert_cause(result, "the file is too large");
        let first_excess_byte = usize::try_from(OVER_PACK.files[0].size_bytes).unwrap() + 1;
        assert_eq!(
            fetch.bytes_read.get(),
            first_excess_byte,
            "reading went past the first byte over the table size"
        );
        assert!(!temp.path().join(".receipt.json").exists());
    }

    #[test]
    fn the_exact_size_passes() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([reply(200, None)]);
        let result = run(&PACK, &fetch, temp.path(), policy);
        assert!(result.is_ok(), "exact-size body should pass: {result:?}");
        assert_eq!(
            std::fs::read(temp.path().join("weights.bin")).unwrap(),
            b"abc"
        );
    }

    #[test]
    fn one_byte_short_is_a_connection_failure() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([Reply {
            body: b"abc".to_vec(),
            ..reply(200, None)
        }]);
        let result = run(&SHORT_PACK, &fetch, temp.path(), policy);
        assert_cause(result, "the connection failed");
    }

    #[test]
    fn no_read_exceeds_the_buffer() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([Reply {
            body: vec![b'x'; 70_000],
            ..reply(200, None)
        }]);
        let result = run(&LARGE_PACK, &fetch, temp.path(), policy);
        assert!(result.is_err());
        assert!(
            fetch.max_read_buffer() <= 65_536,
            "read size was {}",
            fetch.max_read_buffer()
        );
    }

    #[test]
    fn bad_answers_are_server_errors() {
        for (status, location, encoding) in [
            (206, None, None),
            (404, None, None),
            (500, None, None),
            (302, None, None),
            (200, None, Some("gzip")),
        ] {
            let temp = TempDir::new();
            let fetch = FakeFetch::new([Reply {
                content_encoding: encoding,
                ..reply(status, location)
            }]);
            assert_cause(
                run(&PACK, &fetch, temp.path(), policy),
                "the server answered with an error",
            );
        }
    }

    #[test]
    fn transport_failures_end_closed() {
        for failure in [
            FakeFetch::new([]).with_transport_error(FetchError::Connection),
            FakeFetch::new([]).with_transport_error(FetchError::Timeout),
            FakeFetch::new([reply(200, None)]).with_read_error(io::ErrorKind::TimedOut),
        ] {
            let temp = TempDir::new();
            assert_cause(
                run(&PACK, &failure, temp.path(), policy),
                "the connection failed",
            );
            assert!(!temp.path().join("weights.bin.part").exists());
            assert!(!temp.path().join(".receipt.json").exists());
        }
    }

    #[test]
    fn every_request_carries_the_timers() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([
            reply(302, Some("https://second.example.net/final")),
            reply(200, None),
        ]);
        assert!(run(&PACK, &fetch, temp.path(), policy).is_ok());
        assert!(fetch.requests().iter().all(|r| r.lookup_timeout_secs == 10
            && r.connect_timeout_secs == 10
            && r.read_timeout_secs == 30));
    }

    #[test]
    fn a_failed_write_or_rename_ends_closed() {
        // The rename fails: a folder that is larger than the table size sits at
        // the final name of the second file.
        let temp = TempDir::new();
        std::fs::create_dir(temp.path().join("weights.bin")).unwrap();
        let fetch = FakeFetch::new([reply(200, None), reply(200, None)]);
        assert_cause(
            run(&TWO_PACK, &fetch, temp.path(), policy),
            "the disk write failed",
        );
        assert_eq!(fetch.calls().len(), 2);
        assert_eq!(
            std::fs::read(temp.path().join("ready.bin")).unwrap(),
            b"abc"
        );
        assert!(!temp.path().join("weights.bin.part").exists());
        assert!(!temp.path().join(".receipt.json").exists());
    }

    #[test]
    fn a_part_file_that_cannot_be_created_ends_closed() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new();
        let folder = temp.path().join("sub");
        std::fs::create_dir(&folder).unwrap();
        let mode = |bits| std::fs::Permissions::from_mode(bits);
        std::fs::set_permissions(&folder, mode(0o555)).unwrap();
        let fetch = FakeFetch::new([reply(200, None)]);
        let result = run(&NESTED_PACK, &fetch, temp.path(), policy);
        std::fs::set_permissions(&folder, mode(0o755)).unwrap();
        assert_cause(result, "the disk write failed");
        assert_eq!(fetch.calls().len(), 1);
        assert!(!folder.join("weights.bin.part").exists());
        assert!(!temp.path().join(".receipt.json").exists());
    }

    #[test]
    fn a_failed_receipt_keeps_good_files() {
        let temp = TempDir::new();
        std::fs::create_dir(temp.path().join(".receipt.json.tmp")).unwrap();
        let fetch = FakeFetch::new([reply(200, None)]);
        assert_cause(
            run(&PACK, &fetch, temp.path(), policy),
            "the disk write failed",
        );
        assert_eq!(
            std::fs::read(temp.path().join("weights.bin")).unwrap(),
            b"abc"
        );
        assert!(!temp.path().join(".receipt.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_folder_is_refused() {
        let temp = TempDir::new();
        let outside = TempDir::new();
        std::fs::write(outside.path().join("weights.bin"), b"old").unwrap();
        std::os::unix::fs::symlink(outside.path(), temp.path().join("sub")).unwrap();
        let fetch = FakeFetch::new([reply(200, None)]);
        assert_cause(
            run(&NESTED_PACK, &fetch, temp.path(), policy),
            "the disk write failed",
        );
        assert_eq!(
            std::fs::read(outside.path().join("weights.bin")).unwrap(),
            b"old"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_target_is_refused() {
        let temp = TempDir::new();
        let outside = TempDir::new();
        std::fs::write(outside.path().join("target"), b"old").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("target"),
            temp.path().join("weights.bin"),
        )
        .unwrap();
        let fetch = FakeFetch::new([reply(200, None)]);
        assert_cause(
            run(&PACK, &fetch, temp.path(), policy),
            "the disk write failed",
        );
        assert_eq!(
            std::fs::read(outside.path().join("target")).unwrap(),
            b"old"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_part_path_is_refused() {
        let temp = TempDir::new();
        let outside = TempDir::new();
        let outside_file = outside.path().join("important");
        std::fs::write(&outside_file, b"keep").unwrap();
        let link_path = temp.path().join("weights.bin.part");
        let target = outside_file.clone();
        let link = link_path.clone();
        let fetch = FakeFetch::new([reply(200, None)]).with_callback(move |_| {
            std::os::unix::fs::symlink(&target, &link).unwrap();
        });
        assert_cause(
            run(&PACK, &fetch, temp.path(), policy),
            "the disk write failed",
        );
        assert_eq!(std::fs::read(outside_file).unwrap(), b"keep");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_pack_folder_cleanup_preserves_outside_files() {
        let holder = TempDir::new();
        let outside = TempDir::new();
        std::fs::write(outside.path().join("leftover.part"), b"keep part").unwrap();
        std::fs::write(outside.path().join(".receipt.json"), b"keep receipt").unwrap();
        let link = holder.path().join("pack");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        let fetch = FakeFetch::new([]);
        assert_cause(run(&PACK, &fetch, &link, policy), "the disk write failed");
        assert_eq!(
            std::fs::read(outside.path().join("leftover.part")).unwrap(),
            b"keep part"
        );
        assert_eq!(
            std::fs::read(outside.path().join(".receipt.json")).unwrap(),
            b"keep receipt"
        );
        assert!(fetch.calls().is_empty());
    }

    #[test]
    fn a_session_before_the_first_request_stops_all() {
        let temp = TempDir::new();
        let fetch = FakeFetch::new([]);
        let mut p = policy();
        p.set_session_status(meeting_core::protocol::SessionStatus::Running);
        assert_cause(
            run(&PACK, &fetch, temp.path(), move || p.clone()),
            "a meeting is running",
        );
        assert!(fetch.calls().is_empty());
    }

    #[test]
    fn a_session_before_a_stored_pack_changes_nothing() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join("weights.bin"), b"abc").unwrap();
        std::fs::write(temp.path().join(".receipt.json"), b"old").unwrap();
        let fetch = FakeFetch::new([]);
        let mut p = policy();
        p.set_session_status(meeting_core::protocol::SessionStatus::Running);
        assert_cause(
            run(&PACK, &fetch, temp.path(), move || p.clone()),
            "a meeting is running",
        );
        assert!(fetch.calls().is_empty());
        assert_eq!(
            std::fs::read(temp.path().join(".receipt.json")).unwrap(),
            b"old"
        );
    }

    #[test]
    fn a_cancel_wins_over_a_session_at_the_start() {
        let temp = TempDir::new();
        std::fs::write(temp.path().join(".receipt.json"), b"old").unwrap();
        let fetch = FakeFetch::new([]);
        let mut p = policy();
        p.set_session_status(meeting_core::protocol::SessionStatus::Running);
        let cancel = crate::CancelToken::default();
        cancel.cancel();
        let (guard, _) = client(fetch.clone());
        let result = download_pack(
            &ENTRY,
            &PACK,
            Some(crate::confirmation_for_tests("fixture")),
            move || p.clone(),
            &guard,
            temp.path(),
            &cancel,
        );
        assert_cause(result, "the download was cancelled");
        assert!(fetch.calls().is_empty());
        assert_eq!(
            std::fs::read(temp.path().join(".receipt.json")).unwrap(),
            b"old"
        );
    }

    #[test]
    fn a_session_mid_body_stops_the_download() {
        let first_temp = TempDir::new();
        let first_policy = Arc::new(Mutex::new(policy()));
        let first_changing = first_policy.clone();
        let first_reads = Arc::new(SharedCell::new(0));
        let first_read_count = first_reads.clone();
        let first_fetch = FakeFetch::new([reply(200, None)]).with_read_callback(move || {
            first_read_count.set(first_read_count.get() + 1);
            first_changing
                .lock()
                .unwrap()
                .set_session_status(meeting_core::protocol::SessionStatus::Running);
        });
        assert_cause(
            run(&TWO_PACK, &first_fetch, first_temp.path(), move || {
                first_policy.lock().unwrap().clone()
            }),
            "a meeting is running",
        );
        assert_eq!(first_reads.get(), 1, "one inner body read happened");
        assert_eq!(first_fetch.calls().len(), 1);
        assert!(!first_temp.path().join("ready.bin.part").exists());
        assert!(!first_temp.path().join("weights.bin.part").exists());
        assert!(!first_temp.path().join(".receipt.json").exists());

        let second_temp = TempDir::new();
        let second_policy = Arc::new(Mutex::new(policy()));
        let second_changing = second_policy.clone();
        let second_reads = Arc::new(Mutex::new(vec![0, 0]));
        let second_read_count = second_reads.clone();
        let request_number = Arc::new(SharedCell::new(0));
        let current_request = request_number.clone();
        let current_request_for_read = request_number.clone();
        let second_fetch = FakeFetch::new([reply(200, None), reply(200, None)])
            .with_callback(move |number| current_request.set(number))
            .with_read_callback(move || {
                let request = current_request_for_read.get();
                second_read_count.lock().unwrap()[request - 1] += 1;
                if request == 2 {
                    second_changing
                        .lock()
                        .unwrap()
                        .set_session_status(meeting_core::protocol::SessionStatus::Running);
                }
            });
        assert_cause(
            run(&TWO_PACK, &second_fetch, second_temp.path(), move || {
                second_policy.lock().unwrap().clone()
            }),
            "a meeting is running",
        );
        assert_eq!(second_reads.lock().unwrap().as_slice(), &[2, 1]);
        assert_eq!(second_fetch.calls().len(), 2);
        assert_eq!(
            std::fs::read(second_temp.path().join("ready.bin")).unwrap(),
            b"abc"
        );
        assert!(!second_temp.path().join("ready.bin.part").exists());
        assert!(!second_temp.path().join("weights.bin.part").exists());
        assert!(!second_temp.path().join(".receipt.json").exists());
    }

    #[test]
    fn a_timeout_after_a_session_start_is_a_meeting_stop() {
        let temp = TempDir::new();
        let shared = Arc::new(Mutex::new(policy()));
        let changing = shared.clone();
        let fetch = FakeFetch::new([reply(200, None)])
            .with_read_callback(move || {
                changing
                    .lock()
                    .unwrap()
                    .set_session_status(meeting_core::protocol::SessionStatus::Running)
            })
            .with_read_error(io::ErrorKind::TimedOut);
        assert_cause(
            run(&PACK, &fetch, temp.path(), move || {
                shared.lock().unwrap().clone()
            }),
            "a meeting is running",
        );
    }

    fn assert_request_stop_is_prompt(cancel_download: bool) {
        let temp = TempDir::new();
        std::fs::write(temp.path().join("ready.bin"), b"abc").unwrap();
        let gate = Arc::new(BlockedCall::new());
        let fetch = FakeFetch::new([]).with_blocked_call(gate.clone());
        let observed_fetch = fetch.clone();
        let token = crate::CancelToken::default();
        let worker_token = token.clone();
        let current = Arc::new(Mutex::new(policy()));
        let worker_policy = current.clone();
        let dest = temp.path().to_path_buf();
        let worker = std::thread::spawn(move || {
            let (client, _) = client(fetch);
            download_pack(
                entry_for_test_pack(&TWO_PACK),
                &TWO_PACK,
                Some(crate::confirmation_for_tests("fixture")),
                move || worker_policy.lock().unwrap().clone(),
                &client,
                &dest,
                &worker_token,
            )
        });
        gate.wait_until_entered();
        let started = std::time::Instant::now();
        if cancel_download {
            token.cancel();
        } else {
            current
                .lock()
                .unwrap()
                .set_session_status(meeting_core::protocol::SessionStatus::Running);
        }
        let result = std::sync::mpsc::channel();
        // The worker handle is joined only after the fake is released; this
        // channel bounds the caller-side stop latency independently.
        let (sender, receiver) = result;
        let joiner = std::thread::spawn(move || sender.send(worker.join()).unwrap());
        let stopped = receiver.recv_timeout(std::time::Duration::from_secs(2));
        assert!(stopped.is_ok(), "the stop waited for the blocked request");
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        let result = stopped.unwrap().unwrap();
        if cancel_download {
            assert_cause(result, "the download was cancelled");
        } else {
            assert_cause(result, "a meeting is running");
        }
        gate.release();
        joiner.join().unwrap();
        assert_eq!(observed_fetch.calls().len(), 1, "no later request was sent");
        assert_eq!(
            std::fs::read(temp.path().join("ready.bin")).unwrap(),
            b"abc"
        );
        assert!(!temp.path().join("weights.bin.part").exists());
        assert!(!temp.path().join("weights.bin").exists());
        assert!(!temp.path().join(".receipt.json").exists());
    }

    #[test]
    fn cancel_during_a_blocked_request_returns_without_waiting() {
        assert_request_stop_is_prompt(true);
    }

    #[test]
    fn a_meeting_during_a_blocked_request_returns_without_waiting() {
        assert_request_stop_is_prompt(false);
    }

    #[test]
    fn a_connect_timeout_after_a_session_start_is_a_meeting_stop() {
        let temp = TempDir::new();
        let shared = Arc::new(Mutex::new(policy()));
        let changing = shared.clone();
        let fetch = FakeFetch::new([])
            .with_callback(move |_| {
                changing
                    .lock()
                    .unwrap()
                    .set_session_status(meeting_core::protocol::SessionStatus::Running)
            })
            .with_transport_error(FetchError::Timeout);
        assert_cause(
            run(&PACK, &fetch, temp.path(), move || {
                shared.lock().unwrap().clone()
            }),
            "a meeting is running",
        );
    }

    #[test]
    fn a_short_body_after_a_session_start_is_a_meeting_stop() {
        let temp = TempDir::new();
        let shared = Arc::new(Mutex::new(policy()));
        let changing = shared.clone();
        let fetch = FakeFetch::new([Reply {
            body: Vec::new(),
            ..reply(200, None)
        }])
        .with_read_callback(move || {
            changing
                .lock()
                .unwrap()
                .set_session_status(meeting_core::protocol::SessionStatus::Running)
        });
        assert_cause(
            run(&SHORT_PACK, &fetch, temp.path(), move || {
                shared.lock().unwrap().clone()
            }),
            "a meeting is running",
        );
    }

    #[test]
    fn a_cancel_during_a_silent_read_is_a_cancel() {
        let temp = TempDir::new();
        let cancel = crate::CancelToken::default();
        let callback_cancel = cancel.clone();
        let fetch = FakeFetch::new([reply(200, None)])
            .with_read_callback(move || callback_cancel.cancel())
            .with_read_error(io::ErrorKind::TimedOut);
        let (guard, _) = client(fetch.clone());
        let result = download_pack(
            &ENTRY,
            &PACK,
            Some(crate::confirmation_for_tests("fixture")),
            policy,
            &guard,
            temp.path(),
            &cancel,
        );
        assert_cause(result, "the download was cancelled");
        assert!(!temp.path().join("weights.bin.part").exists());
    }

    #[test]
    fn a_cancel_between_files_makes_no_further_request() {
        let temp = TempDir::new();
        let cancel = crate::CancelToken::default();
        let during_first_body = cancel.clone();
        let fetch = FakeFetch::new([reply(200, None)])
            .with_read_callback(move || during_first_body.cancel());
        let (guard, _) = client(fetch.clone());
        let result = download_pack(
            entry_for_test_pack(&TWO_PACK),
            &TWO_PACK,
            Some(crate::confirmation_for_tests("fixture")),
            policy,
            &guard,
            temp.path(),
            &cancel,
        );
        assert_cause(result, "the download was cancelled");
        assert_eq!(fetch.calls().len(), 1);
    }

    #[test]
    fn a_cancel_between_redirect_hops_makes_no_further_request() {
        let temp = TempDir::new();
        let cancel = crate::CancelToken::default();
        let cancel_from_transport = cancel.clone();
        let fetch = FakeFetch::new([
            reply(302, Some("https://second.example.net/weights.bin")),
            reply(200, None),
        ])
        // The redirect answer is dropped after the caller has it and before the
        // next request, so this cancel lands between the two hops.
        .with_body_drop_callback(move || cancel_from_transport.cancel());
        let (guard, _) = client(fetch.clone());

        let result = download_pack(
            &ENTRY,
            &PACK,
            Some(crate::confirmation_for_tests("fixture")),
            policy,
            &guard,
            temp.path(),
            &cancel,
        );

        assert_cause(result, "the download was cancelled");
        assert_eq!(
            fetch.calls(),
            vec!["https://allowed.example.com/weights.bin"]
        );
        assert!(!temp.path().join("weights.bin").exists());
        assert!(!temp.path().join("weights.bin.part").exists());
    }

    #[test]
    fn cancel_stops_before_the_next_block() {
        let temp = TempDir::new();
        let cancel = crate::CancelToken::default();
        let cancel_from_transport = cancel.clone();
        let fetch = FakeFetch::new([reply(200, None), reply(200, None)])
            .with_read_callback(move || cancel_from_transport.cancel());
        let (guard, _) = client(fetch.clone());
        let result = download_pack(
            entry_for_test_pack(&TWO_PACK),
            &TWO_PACK,
            Some(crate::confirmation_for_tests("fixture")),
            policy,
            &guard,
            temp.path(),
            &cancel,
        );
        assert_cause(result, "the download was cancelled");
        assert_eq!(fetch.calls().len(), 1);
        assert!(!temp.path().join("weights.bin.part").exists());
    }

    #[test]
    #[ignore = "downloads about 189 MB from the real hosts; run only with the owner's approval"]
    fn real_client_fetches_two_pinned_files() {
        let selected = [
            ("asr", "vad/vad.onnx", 2_327_524),
            ("translation", "encoder.onnx", 186_873_644),
        ];
        let cases: Vec<_> = selected
            .iter()
            .map(|(pack_id, rel_path, expected_size)| {
                let table_pack = crate::packs()
                    .iter()
                    .find(|pack| pack.id == *pack_id)
                    .expect("compiled-in pack exists");
                let file = table_pack
                    .files
                    .iter()
                    .find(|file| file.rel_path == *rel_path)
                    .expect("compiled-in file exists");
                assert_eq!(file.size_bytes, *expected_size);
                let entry = crate::entries()
                    .iter()
                    .find(|entry| entry.pack == table_pack.id)
                    .expect("compiled-in model entry exists");
                (*table_pack, file, *entry)
            })
            .collect();

        let mut policy = PrivacyPolicy::local_only();
        for host in crate::pinned_hosts() {
            policy.allow_model_host(host).unwrap();
        }
        let log = TestLog::default();
        let client = meeting_core::egress::real_client(&policy, log.clone());

        for (pack, file, _) in &cases {
            let mut url = file.url.to_string();
            let mut chain = Vec::new();
            let mut redirects = 0;
            loop {
                let host = url
                    .strip_prefix("https://")
                    .and_then(|rest| rest.split(['/', '?', '#']).next())
                    .filter(|host| !host.is_empty())
                    .expect("pinned table URL has a host")
                    .to_string();
                chain.push(host);
                let policy_for_fetch = policy.clone();
                let mut response = client
                    .fetch(move || policy_for_fetch.clone(), &|| false, &url)
                    .expect("pinned host is allowed");
                if response.status == 200 {
                    drop(response);
                    break;
                }
                assert!(matches!(response.status, 301 | 302 | 303 | 307 | 308));
                assert!(redirects < MAX_REDIRECTS, "redirect limit exceeded");
                let location = response.location.take().expect("redirect has Location");
                drop(response);
                url = resolve_location(&url, &location).expect("redirect target resolves");
                redirects += 1;
            }
            println!(
                "chain {}/{}: {}",
                pack.id,
                file.rel_path,
                chain.join(" -> ")
            );
            if pack.id == "translation" {
                assert!(chain.len() >= 2, "translation chain has a second host");
                assert_ne!(chain[0], chain[1], "translation chain changes host");
            }
        }
        assert!(
            log.0.lock().unwrap().is_empty(),
            "pinned fetch logged a refusal"
        );

        let temp = TempDir::new();
        for (pack, file, entry) in cases {
            let single_pack = Pack {
                id: pack.id,
                files: std::slice::from_ref(file),
            };
            let dest = temp.path().join(pack.id);
            let policy_for_download = policy.clone();
            download_pack(
                &entry,
                &single_pack,
                Some(crate::confirmation_for_tests(entry.id)),
                move || policy_for_download.clone(),
                &client,
                &dest,
                &crate::CancelToken::default(),
            )
            .expect("pinned single-file pack downloads");

            let stored_path = dest.join(file.rel_path);
            let spec = crate::ModelSpec {
                id: format!("{}/{}", pack.id, file.rel_path),
                url: file.url.to_string(),
                sha256_hex: file.sha256_hex.to_string(),
                size_cap_bytes: file.size_bytes,
            };
            let verified = crate::verify(&spec, &crate::Sha256Hasher, &stored_path)
                .expect("stored file matches its compiled-in SHA-256");
            println!(
                "sha256 {}/{}: {} ({} bytes)",
                pack.id,
                file.rel_path,
                verified.sha256_hex(),
                verified.size_bytes()
            );
            assert_eq!(verified.sha256_hex(), file.sha256_hex);
            assert_eq!(verified.size_bytes(), file.size_bytes);
        }
    }
}
