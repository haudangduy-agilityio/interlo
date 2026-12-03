//! The policy-owned network client (ADR 0007, part 1).
//!
//! `GuardedClient` is the one way to reach a `Transport`. For every request it
//! checks, in this order (A-1 of the M1-12 SPEC): the url is `https://` with a
//! host; no meeting session is active (paused counts, D-103); then the rule of
//! the purpose in the privacy policy. A refusal logs one `privacy.egress.blocked`
//! event that holds an error code and nothing else, and never reaches the
//! transport.
//!
//! The transport takes a `Permit`, and only this module can build one, so code
//! that holds a transport still cannot call it around the guard.
//!
//! ```compile_fail,E0603
//! // No code outside this module can build a permit.
//! let _ = meeting_core::egress::Permit(());
//! ```
//!
//! ```compile_fail,E0277
//! // A permit has no `Default`, so it can not be made on demand either.
//! fn make<T: Default>() -> T {
//!     T::default()
//! }
//! let _ = make::<meeting_core::egress::Permit>();
//! ```
//!
//! ```compile_fail,E0050
//! // The Transport signature requires the guard's permit; an impl and call without one do not compile.
//! use meeting_core::egress::{Transport, TransportError, TransportResponse};
//! struct Silent;
//! impl Transport for Silent {
//!     fn get(&self, _: &str) -> Result<TransportResponse, TransportError> {
//!         Err(TransportError::Unreachable)
//!     }
//! }
//! let _ = Silent.get("https://models.example.com/a.bin");
//! ```
//!
//! ```compile_fail,E0050
//! // The HttpFetch signature requires the guard's permit; an impl and call without one do not compile.
//! use meeting_core::egress::{FetchError, FetchRequest, FetchedResponse, HttpFetch};
//! struct Direct;
//! impl HttpFetch for Direct {
//!     fn get(&self, _: &FetchRequest) -> Result<FetchedResponse, FetchError> {
//!         unreachable!()
//!     }
//! }
//! let _ = Direct.get(&FetchRequest { url: String::new(), lookup_timeout_secs: 10, connect_timeout_secs: 10, read_timeout_secs: 30 });
//! ```
//!
//! The policy is passed by reference at every call. The app keeps one
//! `PrivacyPolicy` and passes that one: a clone made before a meeting starts
//! does not see the session status that is set later.

use crate::policy::{EgressDenied, PrivacyPolicy, Provider};
use crate::protocol::DataKind;
use diagnostics::{code, event};
pub use diagnostics::{export_json_lines, LogEvent};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

const FETCH_POLL_INTERVAL: Duration = Duration::from_millis(25);

mod ureq_client;

/// Build the real guarded model-download client. The policy argument makes the
/// caller hold the gate's policy; each request is checked against the policy
/// source supplied to [`GuardedClient::fetch`].
///
/// ```compile_fail,E0061
/// use meeting_core::egress::{real_client, EgressLog, LogEvent};
/// struct Silent;
/// impl EgressLog for Silent {
///     fn record(&self, _: LogEvent) {}
/// }
/// // A valid log and no policy: the only error is the missing argument.
/// let _client = real_client(Silent);
/// ```
pub fn real_client<L: EgressLog>(
    policy: &PrivacyPolicy,
    log: L,
) -> GuardedClient<impl HttpFetch, L> {
    let _gate_policy = policy;
    GuardedClient::new(ureq_client::UreqFetch::new(), log)
}

/// What a request is for. The purpose picks the rule that the policy applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// User data (audio or text) for a remote provider: local-only mode and a
    /// consent per data kind decide.
    ProviderData { provider: Provider, kind: DataKind },
    /// A model download the owner started: the host must be on the model
    /// allow list.
    ModelDownload,
    /// A driver installer download the owner started: the host must be on the
    /// driver allow list.
    DriverDownload,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub purpose: Purpose,
    pub url: String,
}

/// Prints the kind of the purpose only. The url can hold a credential or a
/// token and the provider id names a service, so neither reaches a log line
/// that formats a request with `{:?}` (guardrail 6).
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let purpose = match self.purpose {
            Purpose::ProviderData { .. } => "ProviderData",
            Purpose::ModelDownload => "ModelDownload",
            Purpose::DriverDownload => "DriverDownload",
        };
        f.debug_struct("Request")
            .field("purpose", &purpose)
            .field("url", &"<hidden>")
            .finish()
    }
}

impl Request {
    pub fn new(purpose: Purpose, url: impl Into<String>) -> Self {
        Self {
            purpose,
            url: url.into(),
        }
    }
}

/// Proof that the guard let a request through. Only this module builds one:
/// the field is private and the type has no `Default` and no `Clone`.
#[derive(Debug)]
pub struct Permit(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransportError {
    #[error("network unreachable")]
    Unreachable,
    #[error("transport failed")]
    Failed,
}

/// The request interface used by `GuardedClient` for whole-response requests.
/// One call is one request to one URL. Implementations do not follow redirects:
/// the caller sends each next hop through the guard again, so every hop is
/// checked.
pub trait Transport {
    fn get(&self, permit: &Permit, url: &str) -> Result<TransportResponse, TransportError>;
}

/// One request of the model downloader. The downloader fills it from the
/// compiled-in table only: the webview never supplies a URL. It carries no
/// cookie, no credential and no body, so there is no field for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchRequest {
    pub url: String,
    /// Maximum time allowed for DNS name lookup.
    pub lookup_timeout_secs: u64,
    /// Seconds from the start of the request until the secure connection is open.
    pub connect_timeout_secs: u64,
    /// Seconds allowed between two received chunks.
    pub read_timeout_secs: u64,
}

/// The answer to one request. The caller reads `body` in chunks it chooses and
/// follows a redirect itself, after it checked `location` with the policy.
pub struct FetchResponse<'a> {
    pub status: u16,
    /// The `Location` header of a redirect answer.
    pub location: Option<String>,
    /// Content-Encoding response header, if present.
    pub content_encoding: Option<String>,
    pub body: Box<dyn std::io::Read + 'a>,
}

/// An owned response produced on a fetch worker. Unlike [`FetchResponse`], it
/// has no policy guard and can cross the worker channel.
pub struct FetchedResponse {
    pub status: u16,
    pub location: Option<String>,
    pub content_encoding: Option<String>,
    pub body: Box<dyn std::io::Read + Send>,
}

/// Why a fetch gave no answer. A status code is an answer, not an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum FetchError {
    #[error("the connection failed")]
    Connection,
    #[error("the connection timed out")]
    Timeout,
}

/// The streaming GET interface used by the model downloader. One call is one
/// request to one URL; implementations do not follow redirects, and the caller
/// sends each next hop through the guard again. `real_client` requires a
/// reference to the gate's policy and an egress log when constructing the
/// production implementation; each fetch authorizes against the policy source
/// passed to [`GuardedClient::fetch`], not a constructor-time snapshot. Callers
/// reach this interface only through the egress guard, which requires HTTPS,
/// refuses requests during an active meeting, and checks the purpose-specific
/// host policy before a request and before each body read.
pub trait HttpFetch: Send + Sync + 'static {
    /// Send one request only after the egress guard issues `permit`.
    fn get(&self, permit: &Permit, request: &FetchRequest) -> Result<FetchedResponse, FetchError>;
}

/// Receives the log event of each refusal.
pub trait EgressLog {
    fn record(&self, event: LogEvent);
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum GuardError {
    #[error("the policy refused the request: {0}")]
    Denied(EgressDenied),
    #[error("the url is not https with a host")]
    BadUrl,
    #[error("a local provider has no network path")]
    LocalProvider,
    #[error("the transport failed: {0}")]
    Transport(TransportError),
}

pub struct GuardedClient<T, L> {
    transport: Arc<T>,
    log: L,
    #[cfg(test)]
    before_send: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<T, L> GuardedClient<T, L> {
    pub fn new(transport: T, log: L) -> Self {
        Self {
            transport: Arc::new(transport),
            log,
            #[cfg(test)]
            before_send: None,
        }
    }
}

impl<T: Transport, L: EgressLog> GuardedClient<T, L> {
    /// Send one GET if the policy allows it. `policy` is read at every call,
    /// so a change of the policy takes effect at the next request.
    pub fn get(
        &self,
        policy: &PrivacyPolicy,
        request: &Request,
    ) -> Result<TransportResponse, GuardError> {
        if let Err(refusal) = admit(policy, request) {
            // The one log event of a refusal: the event name and an error
            // code, nothing else (guardrail 6). No host, url, provider id or
            // text goes in.
            self.log
                .record(LogEvent::new(event::EGRESS_BLOCKED).with_code(refusal.code()));
            return Err(refusal.into());
        }
        self.transport
            .get(&Permit(()), &request.url)
            .map_err(GuardError::Transport)
    }
}

impl<T: HttpFetch, L: EgressLog> GuardedClient<T, L> {
    /// Fetch a model resource using the current policy source.
    ///
    /// Send one model request through the current policy. The policy source is
    /// sampled before the request and before every body read. An off-list host
    /// emits exactly one `NET-01` egress event; malformed plain-http urls do not.
    pub fn fetch<'a, F>(
        &'a self,
        policy_source: F,
        cancelled: &dyn Fn() -> bool,
        url: &str,
    ) -> Result<FetchResponse<'a>, GuardFetchError>
    where
        F: Fn() -> PrivacyPolicy + 'a,
    {
        let policy = policy_source();
        let request = Request::new(Purpose::ModelDownload, url);
        match admit(&policy, &request) {
            Ok(()) => {}
            Err(Refusal::BadUrl) => return Err(GuardFetchError::NotHttps),
            Err(Refusal::Denied(EgressDenied::MeetingRunning)) => {
                return Err(fetch_stop(cancelled, &policy_source)
                    .unwrap_or(GuardFetchError::MeetingRunning));
            }
            Err(Refusal::Denied(EgressDenied::ModelHostNotAllowed(_))) => {
                self.log
                    .record(LogEvent::new(event::EGRESS_BLOCKED).with_code(code::NET_01));
                return Err(GuardFetchError::HostNotAllowed);
            }
            Err(_) => return Err(GuardFetchError::HostNotAllowed),
        }
        if let Some(stop) = fetch_stop(cancelled, &policy_source) {
            return Err(stop);
        }
        let transport = Arc::clone(&self.transport);
        let request = FetchRequest {
            url: url.to_string(),
            lookup_timeout_secs: 10,
            connect_timeout_secs: 10,
            read_timeout_secs: 30,
        };
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let abandoned = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_abandoned = Arc::clone(&abandoned);
        #[cfg(test)]
        let before_send = self.before_send.clone();
        std::thread::Builder::new()
            .spawn(move || {
                #[cfg(test)]
                if let Some(before_send) = before_send {
                    before_send();
                }
                // A request admitted before abandonment counts as sent before the stop.
                if worker_abandoned.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let result = transport.get(&Permit(()), &request);
                // A stopped caller has dropped the receiver: the late answer, an error
                // included, is discarded on purpose. The stop is what the caller reports,
                // and the request ends within its own time limits.
                let _ = sender.send(result);
            })
            .map_err(|_| GuardFetchError::Transport(FetchError::Connection))?;
        let response = loop {
            let received = receiver.recv_timeout(FETCH_POLL_INTERVAL);
            if let Some(stop) = fetch_stop(cancelled, &policy_source) {
                abandoned.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(stop);
            }
            match received {
                Ok(result) => break result.map_err(GuardFetchError::Transport)?,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(GuardFetchError::Transport(FetchError::Connection));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        };
        Ok(FetchResponse {
            status: response.status,
            location: response.location,
            content_encoding: response.content_encoding,
            body: Box::new(GuardedBody {
                inner: response.body,
                policy_source: Box::new(policy_source),
                url: url.to_string(),
                log: &self.log,
                stopped: None,
            }),
        })
    }
}

fn fetch_stop<F>(cancelled: &dyn Fn() -> bool, policy_source: &F) -> Option<GuardFetchError>
where
    F: Fn() -> PrivacyPolicy + ?Sized,
{
    if cancelled() {
        Some(GuardFetchError::Cancelled)
    } else if policy_source().is_session_active() {
        Some(GuardFetchError::MeetingRunning)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum GuardFetchError {
    #[error("the host is not allowed")]
    HostNotAllowed,
    #[error("the link does not use https")]
    NotHttps,
    #[error("a meeting is running")]
    MeetingRunning,
    #[error("the download was cancelled")]
    Cancelled,
    #[error("{0}")]
    Transport(FetchError),
}

struct GuardedBody<'a, L> {
    inner: Box<dyn std::io::Read + 'a>,
    policy_source: Box<dyn Fn() -> PrivacyPolicy + 'a>,
    url: String,
    log: &'a L,
    stopped: Option<(std::io::ErrorKind, &'static str)>,
}

impl<L: EgressLog> std::io::Read for GuardedBody<'_, L> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some((kind, reason)) = self.stopped {
            return Err(std::io::Error::new(kind, reason));
        }
        let policy = (self.policy_source)();
        let request = Request::new(Purpose::ModelDownload, self.url.clone());
        if let Err(refusal) = admit(&policy, &request) {
            let (kind, reason) = match refusal {
                Refusal::BadUrl => (
                    std::io::ErrorKind::InvalidInput,
                    "the link does not use https",
                ),
                Refusal::Denied(EgressDenied::MeetingRunning) => (
                    std::io::ErrorKind::ConnectionAborted,
                    "a meeting is running",
                ),
                Refusal::Denied(EgressDenied::ModelHostNotAllowed(_)) => {
                    self.log
                        .record(LogEvent::new(event::EGRESS_BLOCKED).with_code(code::NET_01));
                    (
                        std::io::ErrorKind::PermissionDenied,
                        "the host is not allowed",
                    )
                }
                _ => (
                    std::io::ErrorKind::PermissionDenied,
                    "the host is not allowed",
                ),
            };
            self.stopped = Some((kind, reason));
            return Err(std::io::Error::new(kind, reason));
        }
        self.inner.read(buf)
    }
}

/// The text between `https://` and the first `/`, `?` or `#`. `None` when the
/// scheme is not exactly `https://` or the authority holds no host (nothing, or
/// only a user and a port such as `user@:443`).
fn https_authority(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let after_user = authority.rsplit('@').next().unwrap_or_default();
    let host = match after_user.strip_prefix('[') {
        Some(ipv6) => ipv6.split(']').next().unwrap_or_default(),
        None => after_user.split(':').next().unwrap_or_default(),
    };
    (!host.is_empty()).then_some(authority)
}

/// Why `admit` refused a request, before any transport was reached.
enum Refusal {
    BadUrl,
    LocalProvider,
    Denied(EgressDenied),
}

impl Refusal {
    /// The error code of the blocked event (A-4).
    fn code(&self) -> &'static str {
        match self {
            Self::BadUrl => code::EGRESS_BAD_URL,
            Self::LocalProvider => code::EGRESS_LOCAL_PROVIDER,
            Self::Denied(EgressDenied::LocalOnly(_)) => code::EGRESS_LOCAL_ONLY,
            Self::Denied(EgressDenied::NoConsent(..)) => code::EGRESS_NO_CONSENT,
            Self::Denied(EgressDenied::MeetingRunning) => code::EGRESS_MEETING_RUNNING,
            Self::Denied(
                EgressDenied::ModelHostNotAllowed(_) | EgressDenied::DriverHostNotAllowed(_),
            ) => code::EGRESS_HOST_NOT_ALLOWED,
        }
    }
}

impl From<Refusal> for GuardError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::BadUrl => Self::BadUrl,
            Refusal::LocalProvider => Self::LocalProvider,
            Refusal::Denied(denied) => Self::Denied(denied),
        }
    }
}

/// The checks of A-1, in order. The first that fails names the refusal.
fn admit(policy: &PrivacyPolicy, request: &Request) -> Result<(), Refusal> {
    let authority = https_authority(&request.url).ok_or(Refusal::BadUrl)?;
    if policy.is_session_active() {
        return Err(Refusal::Denied(EgressDenied::MeetingRunning));
    }
    match &request.purpose {
        Purpose::ProviderData { provider, kind } => {
            // A local provider never needs the network, and the policy allows
            // it everywhere. The guard has no path for it, so a caller can not
            // skip the guard by declaring its provider local.
            if !provider.is_remote() {
                return Err(Refusal::LocalProvider);
            }
            policy.check(provider, *kind)
        }
        Purpose::ModelDownload => policy.check_model_download(authority),
        Purpose::DriverDownload => policy.check_driver_download(authority),
    }
    .map_err(Refusal::Denied)
}

/// Test helpers. Built for this crate's tests and, with the cargo feature
/// `test-support`, for the tests of other crates. Never in the product build.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    /// A transport that records the urls it gets and answers with a fixed
    /// reply. Clones share the record.
    #[derive(Clone)]
    pub struct FakeTransport {
        calls: Arc<Mutex<Vec<String>>>,
        reply: Result<TransportResponse, TransportError>,
    }

    impl FakeTransport {
        pub fn ok() -> Self {
            Self::replying(Ok(TransportResponse {
                status: 200,
                body: Vec::new(),
            }))
        }

        pub fn replying(reply: Result<TransportResponse, TransportError>) -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                reply,
            }
        }

        /// The urls that reached the transport, in order.
        pub fn calls(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl Transport for FakeTransport {
        fn get(&self, _permit: &Permit, url: &str) -> Result<TransportResponse, TransportError> {
            self.calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(url.to_string());
            self.reply.clone()
        }
    }

    /// The network-off transport: every attempt fails and is counted. A test
    /// that expects no network call asserts `attempts() == 0`. Clones share
    /// the counter.
    #[derive(Clone, Default)]
    pub struct NetworkOff {
        attempts: Arc<AtomicUsize>,
    }

    impl NetworkOff {
        pub fn new() -> Self {
            Self::default()
        }

        /// How many times a request reached this transport.
        pub fn attempts(&self) -> usize {
            self.attempts.load(Ordering::SeqCst)
        }
    }

    impl Transport for NetworkOff {
        fn get(&self, _permit: &Permit, _url: &str) -> Result<TransportResponse, TransportError> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            Err(TransportError::Unreachable)
        }
    }

    /// Keeps the events it gets. Clones share the record.
    #[derive(Clone, Default)]
    pub struct RecordingLog {
        events: Arc<Mutex<Vec<LogEvent>>>,
    }

    impl RecordingLog {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn events(&self) -> Vec<LogEvent> {
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl EgressLog for RecordingLog {
        fn record(&self, event: LogEvent) {
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{FakeTransport, NetworkOff, RecordingLog};
    use super::*;
    use crate::protocol::SessionStatus;
    use std::io::Read;

    const MODEL_URL: &str = "https://models.example.com/a.bin";
    const DRIVER_URL: &str = "https://drivers.example.com/d.pkg";

    #[derive(Clone)]
    struct FakeFetch {
        calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl FakeFetch {
        fn new() -> Self {
            Self {
                calls: Default::default(),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HttpFetch for FakeFetch {
        fn get(
            &self,
            _permit: &Permit,
            request: &FetchRequest,
        ) -> Result<FetchedResponse, FetchError> {
            self.calls.lock().unwrap().push(request.url.clone());
            Ok(FetchedResponse {
                status: 200,
                location: None,
                content_encoding: None,
                body: Box::new(std::io::Cursor::new(b"body".to_vec())),
            })
        }
    }

    impl Transport for FakeFetch {
        fn get(&self, _permit: &Permit, _url: &str) -> Result<TransportResponse, TransportError> {
            Ok(TransportResponse {
                status: 200,
                body: vec![],
            })
        }
    }

    fn remote() -> Provider {
        Provider::remote("p")
    }

    fn provider_text() -> Purpose {
        Purpose::ProviderData {
            provider: remote(),
            kind: DataKind::Text,
        }
    }

    fn rig() -> (
        GuardedClient<FakeTransport, RecordingLog>,
        FakeTransport,
        RecordingLog,
    ) {
        let transport = FakeTransport::ok();
        let log = RecordingLog::new();
        (
            GuardedClient::new(transport.clone(), log.clone()),
            transport,
            log,
        )
    }

    fn fetch_rig() -> (
        GuardedClient<FakeFetch, RecordingLog>,
        FakeFetch,
        RecordingLog,
    ) {
        let fetch = FakeFetch::new();
        let log = RecordingLog::new();
        (GuardedClient::new(fetch.clone(), log.clone()), fetch, log)
    }

    struct BlockingFetch {
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl HttpFetch for BlockingFetch {
        fn get(&self, _: &Permit, _: &FetchRequest) -> Result<FetchedResponse, FetchError> {
            let _ = self.entered.send(());
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
            Err(FetchError::Connection)
        }
    }

    #[test]
    fn a_stop_before_the_worker_sends_means_no_request() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc::{self, RecvTimeoutError};

        struct ObservedFetch(mpsc::Sender<()>);
        impl HttpFetch for ObservedFetch {
            fn get(&self, _: &Permit, _: &FetchRequest) -> Result<FetchedResponse, FetchError> {
                let _ = self.0.send(());
                Err(FetchError::Connection)
            }
        }

        let (calls_tx, calls_rx) = mpsc::channel();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let mut client = GuardedClient::new(ObservedFetch(calls_tx), RecordingLog::new());
        client.before_send = Some(Arc::new(move || {
            let _ = entered_tx.send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
        }));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancelled);
        let (result_tx, result_rx) = mpsc::channel();
        let caller = std::thread::spawn(move || {
            let result = client
                .fetch(
                    open_policy,
                    &|| worker_cancel.load(Ordering::SeqCst),
                    MODEL_URL,
                )
                .err();
            drop(client);
            let _ = result_tx.send(result);
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker reached hook");
        cancelled.store(true, Ordering::SeqCst);
        let result = result_rx.recv_timeout(Duration::from_secs(1));
        let _ = release_tx.send(());
        caller.join().unwrap();
        assert_eq!(
            result.expect("fetch stopped"),
            Some(GuardFetchError::Cancelled)
        );
        assert_eq!(
            calls_rx.recv_timeout(Duration::from_secs(5)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn cancelled_before_fetch_sends_no_request() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (_release_tx, release_rx) = std::sync::mpsc::channel();
        let client = GuardedClient::new(
            BlockingFetch {
                entered: entered_tx,
                release: std::sync::Mutex::new(release_rx),
            },
            RecordingLog::new(),
        );
        assert_eq!(
            client.fetch(open_policy, &|| true, MODEL_URL).err(),
            Some(GuardFetchError::Cancelled)
        );
        assert!(entered_rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn cancel_wins_over_meeting_refusal() {
        let (client, fetch, _) = fetch_rig();
        let mut policy = open_policy();
        policy.set_session_status(SessionStatus::Running);
        assert_eq!(
            client
                .fetch(move || policy.clone(), &|| true, MODEL_URL)
                .err(),
            Some(GuardFetchError::Cancelled)
        );
        assert!(fetch.calls().is_empty());
    }

    fn blocked_fetch_stops_promptly(cancel: bool) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let policy = Arc::new(std::sync::Mutex::new(open_policy()));
        let worker_cancel = cancelled.clone();
        let worker_policy = policy.clone();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let client = GuardedClient::new(
                BlockingFetch {
                    entered: entered_tx,
                    release: std::sync::Mutex::new(release_rx),
                },
                RecordingLog::new(),
            );
            let result = client
                .fetch(
                    || worker_policy.lock().unwrap().clone(),
                    &|| worker_cancel.load(Ordering::SeqCst),
                    MODEL_URL,
                )
                .err();
            let _ = result_tx.send(result);
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("request started");
        if cancel {
            cancelled.store(true, Ordering::SeqCst);
        } else {
            policy
                .lock()
                .unwrap()
                .set_session_status(SessionStatus::Running);
        }
        let result = result_rx.recv_timeout(Duration::from_secs(1));
        let _ = release_tx.send(());
        assert_eq!(
            result.expect("fetch stopped within one second"),
            Some(if cancel {
                GuardFetchError::Cancelled
            } else {
                GuardFetchError::MeetingRunning
            })
        );
    }

    #[test]
    fn cancel_during_blocked_fetch_returns_promptly() {
        blocked_fetch_stops_promptly(true);
    }

    #[test]
    fn meeting_during_blocked_fetch_returns_promptly() {
        blocked_fetch_stops_promptly(false);
    }

    #[test]
    fn fetch_refuses_http_before_the_transport() {
        let (client, fetch, log) = fetch_rig();
        // The host is on the list, so only the scheme can refuse this url.
        let result = client.fetch(open_policy, &|| false, "http://models.example.com/a.bin");
        assert_eq!(result.err(), Some(GuardFetchError::NotHttps));
        assert!(fetch.calls().is_empty(), "plain http reached the transport");
        assert!(log.events().is_empty(), "plain http logs no NET-01");
    }

    #[test]
    fn fetch_logs_net01_for_a_host_off_the_list() {
        let (client, fetch, log) = fetch_rig();
        let result = client.fetch(PrivacyPolicy::default, &|| false, MODEL_URL);
        assert_eq!(result.err(), Some(GuardFetchError::HostNotAllowed));
        assert!(fetch.calls().is_empty());
        assert_eq!(log.events().len(), 1);
        assert_eq!(log.events()[0].code(), Some("NET-01"));
    }

    #[test]
    fn fetch_makes_no_request_during_a_session() {
        let (client, fetch, _) = fetch_rig();
        let mut policy = open_policy();
        policy.set_session_status(SessionStatus::Running);
        let result = client.fetch(move || policy.clone(), &|| false, MODEL_URL);
        assert_eq!(result.err(), Some(GuardFetchError::MeetingRunning));
        assert!(
            fetch.calls().is_empty(),
            "a meeting session allowed a request"
        );
    }

    #[test]
    fn a_meeting_seen_just_before_the_send_sends_no_request() {
        let (client, fetch, _) = fetch_rig();
        let reads = std::cell::Cell::new(0);
        // The first read admits the url; the meeting starts before the next one.
        let policy_source = move || {
            let mut policy = open_policy();
            if reads.replace(reads.get() + 1) > 0 {
                policy.set_session_status(SessionStatus::Running);
            }
            policy
        };
        let result = client.fetch(policy_source, &|| false, MODEL_URL);
        assert_eq!(result.err(), Some(GuardFetchError::MeetingRunning));
        assert!(
            fetch.calls().is_empty(),
            "a request followed a seen meeting"
        );
    }

    #[test]
    fn a_body_read_stops_when_a_session_starts() {
        let (client, fetch, _) = fetch_rig();
        let policy = std::sync::Arc::new(std::sync::Mutex::new(open_policy()));
        let policy_source = policy.clone();
        let mut response = client
            .fetch(
                move || policy_source.lock().unwrap().clone(),
                &|| false,
                MODEL_URL,
            )
            .unwrap();
        assert_eq!(fetch.calls().len(), 1);
        policy
            .lock()
            .unwrap()
            .set_session_status(SessionStatus::Running);
        let mut body = Vec::new();
        let result = response.body.read_to_end(&mut body);
        assert!(result.is_err(), "body read continued after meeting started");
        assert!(
            body.is_empty(),
            "body bytes were delivered after meeting started"
        );
    }

    /// local-only off, consent for `p` and `Text`, one host on each list.
    fn open_policy() -> PrivacyPolicy {
        let mut policy = PrivacyPolicy::default();
        policy.set_local_only(false);
        policy.grant("p", DataKind::Text);
        policy
            .allow_model_host("models.example.com")
            .expect("public host");
        policy
            .allow_driver_host("drivers.example.com")
            .expect("public host");
        policy
    }

    fn codes(log: &RecordingLog) -> Vec<Option<&'static str>> {
        log.events().iter().map(LogEvent::code).collect()
    }

    fn assert_one_block(log: &RecordingLog, expected: &'static str) {
        let events = log.events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].name(), event::EGRESS_BLOCKED);
        assert_eq!(events[0].code(), Some(expected));
    }

    #[test]
    fn default_policy_refuses_a_remote_provider_and_logs_local_only() {
        let (client, transport, log) = rig();
        let result = client.get(
            &PrivacyPolicy::default(),
            &Request::new(provider_text(), MODEL_URL),
        );
        assert_eq!(
            result,
            Err(GuardError::Denied(EgressDenied::LocalOnly("p".into())))
        );
        assert!(transport.calls().is_empty());
        assert_one_block(&log, code::EGRESS_LOCAL_ONLY);
    }

    #[test]
    fn local_only_refuses_a_remote_provider_with_consent() {
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::local_only();
        policy.grant("p", DataKind::Audio);
        let request = Request::new(
            Purpose::ProviderData {
                provider: remote(),
                kind: DataKind::Audio,
            },
            MODEL_URL,
        );
        assert!(client.get(&policy, &request).is_err());
        assert!(transport.calls().is_empty());
        assert_one_block(&log, code::EGRESS_LOCAL_ONLY);
    }

    #[test]
    fn remote_provider_without_consent_is_refused_with_no_consent_code() {
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::default();
        policy.set_local_only(false);
        let result = client.get(&policy, &Request::new(provider_text(), MODEL_URL));
        assert_eq!(
            result,
            Err(GuardError::Denied(EgressDenied::NoConsent(
                "p".into(),
                DataKind::Text
            )))
        );
        assert!(transport.calls().is_empty());
        assert_one_block(&log, code::EGRESS_NO_CONSENT);
    }

    #[test]
    fn remote_provider_with_consent_reaches_the_transport_once() {
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::default();
        policy.set_local_only(false);
        policy.grant("p", DataKind::Text);
        let result = client.get(&policy, &Request::new(provider_text(), MODEL_URL));
        assert_eq!(result.map(|r| r.status), Ok(200));
        assert_eq!(transport.calls(), vec![MODEL_URL.to_string()]);
        assert!(log.events().is_empty());
    }

    #[test]
    fn a_local_provider_is_refused_before_the_policy_rule() {
        let local_text = || Purpose::ProviderData {
            provider: Provider::local("l"),
            kind: DataKind::Text,
        };
        // The default policy allows a local provider, so only the guard stops it.
        let (client, transport, log) = rig();
        let result = client.get(
            &PrivacyPolicy::default(),
            &Request::new(local_text(), MODEL_URL),
        );
        assert_eq!(result, Err(GuardError::LocalProvider));
        assert!(transport.calls().is_empty());
        assert_one_block(&log, code::EGRESS_LOCAL_PROVIDER);

        // The session check comes first.
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::default();
        policy.set_session_status(SessionStatus::Running);
        let result = client.get(&policy, &Request::new(local_text(), MODEL_URL));
        assert_eq!(
            result,
            Err(GuardError::Denied(EgressDenied::MeetingRunning))
        );
        assert!(transport.calls().is_empty());
        assert_one_block(&log, code::EGRESS_MEETING_RUNNING);

        // The url check comes first.
        let (client, transport, log) = rig();
        let result = client.get(
            &PrivacyPolicy::default(),
            &Request::new(local_text(), "http://models.example.com/a.bin"),
        );
        assert_eq!(result, Err(GuardError::BadUrl));
        assert!(transport.calls().is_empty());
        assert_one_block(&log, code::EGRESS_BAD_URL);
    }

    #[test]
    fn model_host_off_the_allow_list_is_refused_and_logged() {
        let (client, transport, log) = rig();
        let result = client.get(
            &PrivacyPolicy::default(),
            &Request::new(Purpose::ModelDownload, MODEL_URL),
        );
        assert_eq!(
            result,
            Err(GuardError::Denied(EgressDenied::ModelHostNotAllowed(
                "models.example.com".into()
            )))
        );
        assert!(transport.calls().is_empty());
        assert_one_block(&log, code::EGRESS_HOST_NOT_ALLOWED);
    }

    #[test]
    fn listed_model_host_passes_in_local_only_mode_ignoring_case_path_and_query() {
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::default();
        policy
            .allow_model_host("models.example.com")
            .expect("public host");
        assert!(policy.is_local_only());
        let urls = [
            "https://Models.Example.com/path/a.bin?x=1",
            "https://models.example.com",
            "https://models.example.com?x=1",
            "https://models.example.com#f",
        ];
        for url in urls {
            let result = client.get(&policy, &Request::new(Purpose::ModelDownload, url));
            assert!(result.is_ok(), "{url}");
        }
        assert_eq!(transport.calls().len(), 4);
        assert!(log.events().is_empty());
    }

    #[test]
    fn listed_driver_host_passes_in_local_only_mode() {
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::default();
        policy
            .allow_driver_host("drivers.example.com")
            .expect("public host");
        let result = client.get(&policy, &Request::new(Purpose::DriverDownload, DRIVER_URL));
        assert!(result.is_ok());
        assert_eq!(transport.calls(), vec![DRIVER_URL.to_string()]);
        assert!(log.events().is_empty());
    }

    #[test]
    fn a_model_host_is_refused_as_a_driver_host() {
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::default();
        policy
            .allow_model_host("models.example.com")
            .expect("public host");
        let result = client.get(&policy, &Request::new(Purpose::DriverDownload, MODEL_URL));
        assert_eq!(
            result,
            Err(GuardError::Denied(EgressDenied::DriverHostNotAllowed(
                "models.example.com".into()
            )))
        );
        assert!(transport.calls().is_empty());
        assert_one_block(&log, code::EGRESS_HOST_NOT_ALLOWED);
    }

    #[test]
    fn a_driver_host_is_refused_as_a_model_host() {
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::default();
        policy
            .allow_driver_host("drivers.example.com")
            .expect("public host");
        let result = client.get(&policy, &Request::new(Purpose::ModelDownload, DRIVER_URL));
        assert_eq!(
            result,
            Err(GuardError::Denied(EgressDenied::ModelHostNotAllowed(
                "drivers.example.com".into()
            )))
        );
        assert!(transport.calls().is_empty());
        assert_one_block(&log, code::EGRESS_HOST_NOT_ALLOWED);
    }

    #[test]
    fn a_url_that_is_not_a_usable_https_url_is_refused_for_every_purpose() {
        let (client, transport, log) = rig();
        let policy = open_policy();
        let bad = [
            "http://models.example.com/a.bin",
            "ftp://models.example.com/a.bin",
            "models.example.com/a.bin",
            "https:///a.bin",
        ];
        let purposes = [
            provider_text(),
            Purpose::ModelDownload,
            Purpose::DriverDownload,
        ];
        for url in bad {
            for purpose in &purposes {
                let result = client.get(&policy, &Request::new(purpose.clone(), url));
                assert_eq!(result, Err(GuardError::BadUrl), "{url} {purpose:?}");
            }
        }
        let upper = client.get(
            &policy,
            &Request::new(Purpose::ModelDownload, "HTTPS://models.example.com/a.bin"),
        );
        assert_eq!(upper, Err(GuardError::BadUrl));
        assert!(transport.calls().is_empty());
        // 4 bad urls x 3 purposes, plus the upper-case scheme.
        assert_eq!(codes(&log), vec![Some(code::EGRESS_BAD_URL); 4 * 3 + 1]);

        // The url check comes before the policy check (A-1).
        let (client, _, log) = rig();
        let result = client.get(
            &PrivacyPolicy::default(),
            &Request::new(provider_text(), "http://x.example.com/"),
        );
        assert_eq!(result, Err(GuardError::BadUrl));
        assert_one_block(&log, code::EGRESS_BAD_URL);
    }

    #[test]
    fn an_authority_without_a_host_is_a_bad_url() {
        let (client, transport, log) = rig();
        let policy = open_policy();
        let urls = [
            "https://:443/x",
            "https://user@/x",
            "https://@/x",
            "https://user:pw@:8080/x",
        ];
        let purposes = [
            provider_text(),
            Purpose::ModelDownload,
            Purpose::DriverDownload,
        ];
        for url in urls {
            for purpose in &purposes {
                let result = client.get(&policy, &Request::new(purpose.clone(), url));
                assert_eq!(result, Err(GuardError::BadUrl), "{url} {purpose:?}");
            }
        }
        assert!(transport.calls().is_empty());
        assert_eq!(
            codes(&log),
            vec![Some(code::EGRESS_BAD_URL); urls.len() * purposes.len()]
        );
    }

    #[test]
    fn a_request_prints_no_url_and_no_provider_id_in_debug() {
        let request = Request::new(
            Purpose::ProviderData {
                provider: Provider::remote("secret-provider"),
                kind: DataKind::Text,
            },
            "https://user:secret-pw@secret-host.example/private?token=abc",
        );
        let printed = format!("{request:?}");
        for secret in ["secret-pw", "secret-host", "secret-provider", "token"] {
            assert!(!printed.contains(secret), "{secret} in {printed}");
        }
    }

    #[test]
    fn the_whole_authority_must_match_the_listed_host() {
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::default();
        policy
            .allow_model_host("models.example.com")
            .expect("public host");
        let urls = [
            "https://models.example.com@evil.example/a",
            "https://models.example.com:8443/a",
            "https://evil.example\\@models.example.com/a",
            "https://models.example.com.evil.example/a",
            "https://models.example.com%2F@evil.example/a",
        ];
        for url in urls {
            let result = client.get(&policy, &Request::new(Purpose::ModelDownload, url));
            assert!(
                matches!(
                    result,
                    Err(GuardError::Denied(EgressDenied::ModelHostNotAllowed(_)))
                ),
                "{url}: {result:?}"
            );
        }
        assert!(transport.calls().is_empty());
        assert_eq!(
            codes(&log),
            vec![Some(code::EGRESS_HOST_NOT_ALLOWED); urls.len()]
        );
    }

    #[test]
    fn the_first_failing_check_names_the_code() {
        let (client, transport, log) = rig();
        let mut policy = PrivacyPolicy::default();
        policy.set_session_status(SessionStatus::Running);
        let bad_url = Request::new(Purpose::ModelDownload, "http://models.example.com/a");
        assert_eq!(client.get(&policy, &bad_url), Err(GuardError::BadUrl));
        let busy = Request::new(Purpose::ModelDownload, "https://models.example.com/a");
        assert_eq!(
            client.get(&policy, &busy),
            Err(GuardError::Denied(EgressDenied::MeetingRunning))
        );
        assert!(transport.calls().is_empty());
        assert_eq!(
            codes(&log),
            vec![
                Some(code::EGRESS_BAD_URL),
                Some(code::EGRESS_MEETING_RUNNING)
            ]
        );
    }

    fn three_requests() -> [Request; 3] {
        [
            Request::new(provider_text(), MODEL_URL),
            Request::new(Purpose::ModelDownload, MODEL_URL),
            Request::new(Purpose::DriverDownload, DRIVER_URL),
        ]
    }

    #[test]
    fn every_purpose_is_refused_while_the_session_is_active() {
        let (client, transport, log) = rig();
        let mut policy = open_policy();
        for status in [
            SessionStatus::Preparing,
            SessionStatus::Running,
            SessionStatus::Paused,
            SessionStatus::Stopping,
        ] {
            policy.set_session_status(status);
            for request in three_requests() {
                let result = client.get(&policy, &request);
                assert_eq!(
                    result,
                    Err(GuardError::Denied(EgressDenied::MeetingRunning)),
                    "{status:?} {request:?}"
                );
            }
        }
        assert!(transport.calls().is_empty());
        // 4 active statuses x 3 requests.
        assert_eq!(codes(&log), vec![Some(code::EGRESS_MEETING_RUNNING); 4 * 3]);
    }

    #[test]
    fn the_network_opens_again_when_the_session_is_idle_completed_or_failed() {
        let (client, transport, log) = rig();
        let mut policy = open_policy();
        for status in [
            SessionStatus::Idle,
            SessionStatus::Completed,
            SessionStatus::Failed,
        ] {
            policy.set_session_status(status);
            for request in three_requests() {
                assert!(client.get(&policy, &request).is_ok(), "{status:?}");
            }
        }
        assert_eq!(transport.calls().len(), 9);
        assert!(log.events().is_empty());
    }

    #[test]
    fn a_refusal_ends_when_the_session_ends() {
        let (client, transport, _log) = rig();
        let mut policy = open_policy();
        let request = Request::new(Purpose::ModelDownload, MODEL_URL);
        policy.set_session_status(SessionStatus::Running);
        assert!(client.get(&policy, &request).is_err());
        policy.set_session_status(SessionStatus::Idle);
        assert!(client.get(&policy, &request).is_ok());
        assert_eq!(transport.calls().len(), 1);
    }

    #[test]
    fn a_transport_failure_is_passed_on_and_not_logged_as_a_block() {
        let transport = FakeTransport::replying(Err(TransportError::Unreachable));
        let log = RecordingLog::new();
        let client = GuardedClient::new(transport.clone(), log.clone());
        let result = client.get(
            &open_policy(),
            &Request::new(Purpose::ModelDownload, MODEL_URL),
        );
        assert_eq!(
            result,
            Err(GuardError::Transport(TransportError::Unreachable))
        );
        assert_eq!(transport.calls().len(), 1);
        assert!(log.events().is_empty());
    }

    #[test]
    fn blocked_events_carry_no_host_url_provider_or_text() {
        let (client, _transport, log) = rig();
        let secret = "secret-host.example/private/path?token=abc";
        let https = format!("https://{secret}");
        let provider = Purpose::ProviderData {
            provider: Provider::remote("secret-provider"),
            kind: DataKind::Text,
        };
        let model = Purpose::ModelDownload;

        let _ = client.get(
            &PrivacyPolicy::default(),
            &Request::new(provider.clone(), https.clone()),
        );
        let mut no_consent = PrivacyPolicy::default();
        no_consent.set_local_only(false);
        let _ = client.get(&no_consent, &Request::new(provider.clone(), https.clone()));
        let _ = client.get(
            &PrivacyPolicy::default(),
            &Request::new(model.clone(), https.clone()),
        );
        for scheme in ["http://", "ftp://", "", "https:///"] {
            let _ = client.get(
                &PrivacyPolicy::default(),
                &Request::new(model.clone(), format!("{scheme}{secret}")),
            );
        }
        let mut busy = PrivacyPolicy::default();
        busy.set_local_only(false);
        busy.grant("secret-provider", DataKind::Text);
        busy.allow_model_host("secret-host.example")
            .expect("public host");
        busy.allow_driver_host("secret-host.example")
            .expect("public host");
        busy.set_session_status(SessionStatus::Running);
        for purpose in [provider, model, Purpose::DriverDownload] {
            let _ = client.get(&busy, &Request::new(purpose, https.clone()));
        }

        let events = log.events();
        // 1 + 1 + 1 + 4 bad urls + 3 purposes while the session is active.
        assert_eq!(events.len(), 10);
        let out = diagnostics::export_json_lines(&events, true).expect("export");
        for line in out.lines() {
            assert!(line.contains(event::EGRESS_BLOCKED), "{line}");
            assert!(line.contains("\"code\":\"E_EGRESS_"), "{line}");
        }
        for secret in ["secret-host", "secret-provider", "private", "token"] {
            assert!(!out.contains(secret), "{secret} leaked: {out}");
        }
    }

    #[test]
    fn a_refusal_does_not_change_the_policy() {
        let (client, _transport, _log) = rig();
        let setups: Vec<(PrivacyPolicy, Request)> = {
            let mut busy = open_policy();
            busy.set_session_status(SessionStatus::Running);
            let mut no_consent = PrivacyPolicy::default();
            no_consent.set_local_only(false);
            vec![
                (
                    PrivacyPolicy::default(),
                    Request::new(provider_text(), MODEL_URL),
                ),
                (no_consent, Request::new(provider_text(), MODEL_URL)),
                (
                    PrivacyPolicy::default(),
                    Request::new(Purpose::ModelDownload, MODEL_URL),
                ),
                (busy, Request::new(Purpose::ModelDownload, MODEL_URL)),
            ]
        };
        for (policy, request) in setups {
            let before = policy.clone();
            assert!(client.get(&policy, &request).is_err());
            assert_eq!(policy, before);
        }
    }

    #[test]
    fn network_off_counts_attempts() {
        let off = NetworkOff::new();
        let client = GuardedClient::new(off.clone(), RecordingLog::new());
        let mut policy = PrivacyPolicy::default();
        policy
            .allow_model_host("models.example.com")
            .expect("public host");
        let refused = client.get(&policy, &Request::new(provider_text(), MODEL_URL));
        assert!(refused.is_err());
        assert_eq!(off.attempts(), 0);
        let allowed = client.get(&policy, &Request::new(Purpose::ModelDownload, MODEL_URL));
        assert_eq!(
            allowed,
            Err(GuardError::Transport(TransportError::Unreachable))
        );
        assert_eq!(off.attempts(), 1);
    }
}
