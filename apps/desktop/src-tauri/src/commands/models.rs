use meeting_core::egress::{real_client, GuardedClient, HttpFetch};
#[cfg(test)]
use meeting_core::egress::{FetchError, FetchRequest, FetchedResponse, Permit};
use meeting_core::policy::PrivacyPolicy;
use model_store::{
    CancelToken, DownloadFailure, DownloadRegistry, ModelEntry, ModelError, OwnerConfirmation,
};
use std::path::{Path, PathBuf};
use tauri::Manager;

use crate::commands::meeting;
use crate::egress_log::StderrEgressLog;
use crate::ipc::{
    CancelModelDownloadArgs, DownloadModelArgs, ErrorCode, IpcError, IpcResult, ModelInfo,
    ModelState,
};
use crate::native_confirm::{self, ConfirmPrompt};

/// Sample rows. Tests and a `demo-data` build only.
#[cfg(any(test, feature = "demo-data"))]
pub fn sample_models() -> Vec<ModelInfo> {
    // Names, licence lines and flags come from the compiled-in table; the sizes
    // and states are sample values.
    model_store::entries()
        .iter()
        .map(|entry| {
            let (size_bytes, state) = match entry.id {
                "sr" => (244_000_000, ModelState::Ok),
                "tr" => (312_000_000, ModelState::Ok),
                "enV" => (63_000_000, ModelState::Missing),
                "viV" => (58_000_000, ModelState::Ok),
                other => unreachable!("sample sizes cover every table id, not {other}"),
            };
            ModelInfo {
                id: entry.id.to_string(),
                name: entry.name.to_string(),
                size_bytes,
                state,
                licence: entry.licence.to_string(),
                non_commercial: entry.non_commercial,
            }
        })
        .collect()
}

/// The model list the owner sees. There is no disk scan yet (the table gives
/// names and licences only), so a default build answers `NOT_IMPLEMENTED`
/// instead of inventing sizes and states.
#[cfg(any(test, feature = "demo-data"))]
pub fn current_models() -> IpcResult<Vec<ModelInfo>> {
    Ok(sample_models())
}

/// See the `demo-data` variant above.
#[cfg(not(any(test, feature = "demo-data")))]
pub fn current_models() -> IpcResult<Vec<ModelInfo>> {
    Err(IpcError::not_implemented("Model list"))
}

/// Show `downloading` for every model whose pack has a download running.
pub fn mark_running_downloads(
    mut models: Vec<ModelInfo>,
    registry: &DownloadRegistry,
) -> Vec<ModelInfo> {
    for model in &mut models {
        let running =
            model_store::entry_for(&model.id).is_some_and(|entry| registry.is_running(entry.pack));
        if running {
            model.state = ModelState::Downloading;
        }
    }
    models
}

/// The list the webview gets: the current rows, with the running downloads on top.
pub fn listed_models(registry: &DownloadRegistry) -> IpcResult<Vec<ModelInfo>> {
    Ok(mark_running_downloads(current_models()?, registry))
}

#[tauri::command]
pub async fn list_models(
    registry: tauri::State<'_, DownloadRegistry>,
) -> IpcResult<Vec<ModelInfo>> {
    listed_models(&registry)
}

/// A model id is an exact id of the compiled-in table (ADR 0012, D-52). The
/// webview can send no url, host or path: an id that is not in the table, in
/// whatever form, is unknown.
fn require_in<'a>(table: &'a [ModelEntry], id: &str) -> IpcResult<&'a ModelEntry> {
    model_store::entry_in(table, id)
        .ok_or_else(|| IpcError::invalid_input(format!("Unknown model: {id}.")))
}

fn require_entry(id: &str) -> IpcResult<&'static ModelEntry> {
    require_in(model_store::entries(), id)
}

/// The refusals that need no dialog and no disk, in order: unknown id
/// (`INVALID_INPUT`), then licence not accepted (`INVALID_INPUT`).
///
/// `licence_accepted` comes from the webview, so it is not proof that the owner
/// clicked (ADR 0006). The proof is an `OwnerConfirmation`, which only the
/// shell's native dialog can make. The flag is read per call and never stored.
pub fn check_download_request(id: &str, licence_accepted: bool) -> IpcResult<&'static ModelEntry> {
    let entry = require_entry(id)?;
    if !licence_accepted {
        return Err(IpcError::invalid_input("Accept the licence first."));
    }
    Ok(entry)
}

/// The models folder (D-6): `<home>/Library/Application Support/Interlo/models`.
/// M1-42 owns the standard storage path and replaces this.
pub fn models_dir_in(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Interlo/models")
}

/// The folder for a given `HOME` value. A missing or relative value gives
/// `None`: a relative path would put the models in whatever folder the app
/// started in.
fn models_dir_from_home(home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let home = PathBuf::from(home?);
    home.is_absolute().then(|| models_dir_in(&home))
}

fn models_dir() -> Option<PathBuf> {
    models_dir_from_home(std::env::var_os("HOME"))
}

/// The policy a model download runs under: local-only mode, and the model hosts
/// of the compiled-in table (`PINNED_HOSTS`) on the allow list, nothing else.
pub fn download_policy() -> PrivacyPolicy {
    let mut policy = PrivacyPolicy::local_only();
    for host in model_store::pinned_hosts() {
        // A host that the policy rejects stays off the list, so its download
        // fails closed; the test `the_download_policy_allows_every_pinned_host_and_no_other`
        // pins the table.
        let _ = policy.allow_model_host(host);
    }
    policy
}

/// What one download hands to the transfer step.
pub struct TransferJob {
    pub entry: &'static ModelEntry,
    pub confirmation: OwnerConfirmation,
    pub token: CancelToken,
    /// `<models folder>/<pack>`: the folder the pack's files and `.part` files use.
    pub pack_dir: PathBuf,
}

fn run_transfer<T, L, F>(
    job: TransferJob,
    policy_source: F,
    client: &GuardedClient<T, L>,
) -> Result<(), ModelError>
where
    T: HttpFetch,
    L: meeting_core::egress::EgressLog,
    F: Fn() -> PrivacyPolicy,
{
    model_store::download_pack(
        job.entry,
        model_store::pack_of(job.entry),
        Some(job.confirmation),
        policy_source,
        client,
        &job.pack_dir,
        &job.token,
    )
}

fn run_transfer_with_live_policy<T, L, F, B>(
    job: TransferJob,
    current_policy: F,
    build_client: B,
) -> Result<(), ModelError>
where
    T: HttpFetch,
    L: meeting_core::egress::EgressLog,
    F: Fn() -> PrivacyPolicy,
    B: FnOnce(&PrivacyPolicy) -> GuardedClient<T, L>,
{
    let initial_policy = current_policy();
    let client = build_client(&initial_policy);
    run_transfer(job, current_policy, &client)
}

/// `MEETING_RUNNING` while a meeting runs or starts: nothing is downloaded then.
fn refuse_during_meeting(meeting_running: &dyn Fn() -> bool) -> IpcResult<()> {
    if meeting_running() {
        return Err(IpcError::new(
            ErrorCode::MeetingRunning,
            "A meeting is running.",
        ));
    }
    Ok(())
}

/// The whole `download_model` flow. Refusals run in this order: unknown id,
/// licence not accepted (`INVALID_INPUT`), a meeting (`MEETING_RUNNING`), a
/// download of the pack already running (`INVALID_INPUT`); only then the dialog.
/// A meeting that began while the dialog was open refuses the confirmed download.
/// The pack is registered before the dialog opens, so a second request for the
/// same pack is refused while the first dialog is up, and the registry lock is
/// never held while it is open.
///
/// A declined dialog returns Ok and changes nothing (D-3). A cancel (during the
/// dialog or transfer) also returns Ok and leaves no `.part` file.
pub fn request_download_with(
    id: &str,
    licence_accepted: bool,
    registry: &DownloadRegistry,
    models_dir: &Path,
    meeting_running: &dyn Fn() -> bool,
    confirm: impl FnOnce(&ConfirmPrompt) -> Option<OwnerConfirmation>,
    transfer: impl FnOnce(TransferJob) -> Result<(), ModelError>,
) -> IpcResult<()> {
    let entry = check_download_request(id, licence_accepted)?;
    refuse_during_meeting(meeting_running)?;
    let guard = registry
        .begin(entry.pack)
        .map_err(|_| IpcError::invalid_input("Already downloading."))?;
    let Some(confirmation) = confirm(&native_confirm::prompt_for(entry)) else {
        return Ok(());
    };
    if guard.token().is_cancelled() {
        return Ok(());
    }
    refuse_during_meeting(meeting_running)?;
    let pack_dir = models_dir.join(entry.pack);
    let job = TransferJob {
        entry,
        confirmation,
        token: guard.token().clone(),
        pack_dir: pack_dir.clone(),
    };
    match transfer(job) {
        Ok(()) => Ok(()),
        Err(ModelError::Download(DownloadFailure::Cancelled)) => {
            // A leftover partial file is removed at the next start of the pack
            // (M1-04.4), so a failed cleanup does not turn a cancel into an error.
            let _ = model_store::remove_partial_files(&pack_dir);
            Ok(())
        }
        Err(ModelError::Download(DownloadFailure::MeetingRunning)) => Err(IpcError::new(
            ErrorCode::MeetingRunning,
            "A meeting is running.",
        )),
        Err(ModelError::Download(cause)) => Err(model_download_error(cause)),
        Err(ModelError::Io(_)) => Err(model_download_error(DownloadFailure::DiskWrite)),
        Err(_) => Err(model_download_error(DownloadFailure::ServerError)),
    }
}

fn model_download_error(cause: DownloadFailure) -> IpcError {
    IpcError::new(ErrorCode::ModelError, format!("Download failed: {cause}."))
}

/// `request_download_with` with the native dialog, the model-store downloader and
/// the models folder of the app.
pub fn request_download(
    app: &tauri::AppHandle,
    registry: &DownloadRegistry,
    id: &str,
    licence_accepted: bool,
) -> IpcResult<()> {
    // Refuse a bad request before anything reads the home folder.
    check_download_request(id, licence_accepted)?;
    let Some(dir) = models_dir() else {
        return Err(model_download_error(DownloadFailure::DiskWrite));
    };
    request_download_with_app(
        app,
        registry,
        id,
        licence_accepted,
        &dir,
        |prompt| native_confirm::confirm_download(app, prompt),
        |policy| real_client(policy, StderrEgressLog::stderr()),
    )
}

fn request_download_with_app<R, T, L, B>(
    app: &tauri::AppHandle<R>,
    registry: &DownloadRegistry,
    id: &str,
    licence_accepted: bool,
    dir: &Path,
    confirm: impl FnOnce(&ConfirmPrompt) -> Option<OwnerConfirmation>,
    build_client: B,
) -> IpcResult<()>
where
    R: tauri::Runtime,
    T: HttpFetch,
    L: meeting_core::egress::EgressLog,
    B: FnOnce(&PrivacyPolicy) -> GuardedClient<T, L>,
{
    request_download_with(
        id,
        licence_accepted,
        registry,
        dir,
        &|| meeting::meeting_running(app),
        confirm,
        |job| run_transfer_with_live_policy(job, || meeting::policy(app), build_client),
    )
}

/// Unknown id: `INVALID_INPUT`. Known id: ask the running download of its pack to
/// stop, and return Ok whether one runs or not.
pub fn request_cancel_download(id: &str, registry: &DownloadRegistry) -> IpcResult<()> {
    let entry = require_entry(id)?;
    registry.cancel(entry.pack);
    Ok(())
}

/// Waits for the dialog and the whole download (D-2), so it runs on a blocking
/// thread and never holds a lock that `cancel_model_download` needs.
#[tauri::command]
pub async fn download_model(
    app: tauri::AppHandle,
    id: String,
    licence_accepted: bool,
) -> IpcResult<()> {
    let args = DownloadModelArgs {
        id,
        licence_accepted,
    };
    tauri::async_runtime::spawn_blocking(move || {
        let registry = app.state::<DownloadRegistry>();
        request_download(&app, &registry, &args.id, args.licence_accepted)
    })
    .await
    .unwrap_or_else(|_| Err(model_download_error(DownloadFailure::ServerError)))
}

#[tauri::command]
pub async fn cancel_model_download(
    registry: tauri::State<'_, DownloadRegistry>,
    id: String,
) -> IpcResult<()> {
    let args = CancelModelDownloadArgs { id };
    request_cancel_download(&args.id, &registry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::setup::sample_setup_status;
    use crate::ipc::{SetupGroup, SetupItemId};
    use model_store::DownloadFailure;
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    /// The test transfer keeps the production download path but supplies a fake transport.
    fn store_transfer(
        fetch: Arc<dyn HttpFetch>,
        policy: PrivacyPolicy,
    ) -> impl FnOnce(TransferJob) -> Result<(), ModelError> {
        move |job| {
            let client = GuardedClient::new(SharedFetch(fetch), StderrEgressLog::stderr());
            run_transfer(job, || policy.clone(), &client)
        }
    }

    struct SharedFetch(Arc<dyn HttpFetch>);

    impl HttpFetch for SharedFetch {
        fn get(
            &self,
            permit: &Permit,
            request: &FetchRequest,
        ) -> Result<FetchedResponse, FetchError> {
            self.0.get(permit, request)
        }
    }

    const IDS: [&str; 4] = ["sr", "tr", "enV", "viV"];

    /// A fetch that counts its calls and always fails.
    #[derive(Default)]
    struct CountingFetch(AtomicU32);

    impl HttpFetch for CountingFetch {
        fn get(
            &self,
            _permit: &meeting_core::egress::Permit,
            _request: &FetchRequest,
        ) -> Result<FetchedResponse, FetchError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(FetchError::Connection)
        }
    }

    struct RevokingFetch {
        policy: Arc<Mutex<PrivacyPolicy>>,
        calls: AtomicU32,
    }

    impl HttpFetch for RevokingFetch {
        fn get(
            &self,
            _permit: &Permit,
            _request: &FetchRequest,
        ) -> Result<FetchedResponse, FetchError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.policy
                .lock()
                .unwrap()
                .revoke_model_host("second.example.net");
            Ok(FetchedResponse {
                status: 302,
                location: Some("https://second.example.net/next".into()),
                content_encoding: None,
                body: Box::new(std::io::Cursor::new(Vec::<u8>::new())),
            })
        }
    }

    struct StartMeetingOnRead {
        bytes: std::io::Cursor<Vec<u8>>,
        on_first_read: Arc<dyn Fn() + Send + Sync>,
        reads: Arc<AtomicU32>,
        started: bool,
    }

    impl std::io::Read for StartMeetingOnRead {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if !self.started {
                self.started = true;
                (self.on_first_read)();
            }
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.bytes.read(buffer)
        }
    }

    struct MeetingStartFetch {
        calls: Arc<AtomicU32>,
        reads: Arc<AtomicU32>,
        on_first_read: Arc<dyn Fn() + Send + Sync>,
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

        fn wait_until_entered(&self) {
            let state = self.state.lock().unwrap();
            let (state, _) = self
                .changed
                .wait_timeout_while(state, std::time::Duration::from_secs(5), |state| !state.0)
                .unwrap();
            assert!(state.0, "fake request did not start");
        }

        fn block_transport(&self) {
            let mut state = self.state.lock().unwrap();
            state.0 = true;
            self.changed.notify_all();
            let _ = self
                .changed
                .wait_timeout_while(state, std::time::Duration::from_secs(5), |state| !state.1)
                .unwrap();
        }

        fn release(&self) {
            self.state.lock().unwrap().1 = true;
            self.changed.notify_all();
        }
    }

    struct BlockingFetch {
        gate: Arc<BlockedCall>,
        calls: Arc<AtomicU32>,
    }

    impl HttpFetch for BlockingFetch {
        fn get(
            &self,
            _permit: &Permit,
            _request: &FetchRequest,
        ) -> Result<FetchedResponse, FetchError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.gate.block_transport();
            Err(FetchError::Connection)
        }
    }

    impl HttpFetch for MeetingStartFetch {
        fn get(
            &self,
            _permit: &Permit,
            _request: &FetchRequest,
        ) -> Result<FetchedResponse, FetchError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(FetchedResponse {
                status: 200,
                location: None,
                content_encoding: None,
                body: Box::new(StartMeetingOnRead {
                    bytes: std::io::Cursor::new(b"partial".to_vec()),
                    on_first_read: self.on_first_read.clone(),
                    reads: self.reads.clone(),
                    started: false,
                }),
            })
        }
    }

    /// A folder in the temp dir that is removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("interlo-models-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn is_empty(&self) -> bool {
            std::fs::read_dir(&self.0).unwrap().next().is_none()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Everything one download request needs, with a fake dialog that counts.
    struct Env {
        registry: DownloadRegistry,
        dir: TempDir,
        fetch: Arc<CountingFetch>,
        policy: PrivacyPolicy,
        asked: Cell<u32>,
        prompts: RefCell<Vec<native_confirm::ConfirmPrompt>>,
    }

    impl Env {
        fn new() -> Self {
            Self {
                registry: DownloadRegistry::default(),
                dir: TempDir::new(),
                fetch: Arc::new(CountingFetch::default()),
                policy: download_policy(),
                asked: Cell::new(0),
                prompts: RefCell::new(Vec::new()),
            }
        }

        /// One `download_model` call; `owner_confirms` is what the dialog answers.
        fn download(&self, id: &str, accepted: bool, owner_confirms: bool) -> IpcResult<()> {
            request_download_with(
                id,
                accepted,
                &self.registry,
                self.dir.path(),
                &|| false,
                |prompt| {
                    self.asked.set(self.asked.get() + 1);
                    self.prompts.borrow_mut().push(prompt.clone());
                    owner_confirms.then(|| native_confirm::confirmation_for_tests(&prompt.model_id))
                },
                store_transfer(self.fetch.clone(), self.policy.clone()),
            )
        }

        fn state_of(&self, id: &str) -> ModelState {
            listed_models(&self.registry)
                .unwrap()
                .into_iter()
                .find(|m| m.id == id)
                .unwrap()
                .state
        }
    }

    #[test]
    fn model_info_uses_camel_case_names() {
        let json = serde_json::to_value(&sample_models()[0]).unwrap();
        assert_eq!(json["sizeBytes"], 244_000_000u64);
        assert_eq!(json["state"], "ok");
    }

    #[test]
    fn refusals_make_no_request() {
        let env = Env::new();
        let unknown = env
            .download("https://bad.invalid/file", true, true)
            .unwrap_err();
        assert_eq!(unknown.code, ErrorCode::InvalidInput);
        assert_eq!(unknown.message, "Unknown model: https://bad.invalid/file.");
        let no_licence = env.download("sr", false, true).unwrap_err();
        assert_eq!(no_licence.code, ErrorCode::InvalidInput);
        assert_eq!(no_licence.message, "Accept the licence first.");
        assert_eq!(env.download("sr", true, false), Ok(()));
        let running = env.registry.begin("voice").unwrap();
        let duplicate = env.download("enV", true, true).unwrap_err();
        assert_eq!(duplicate.code, ErrorCode::InvalidInput);
        assert_eq!(duplicate.message, "Already downloading.");
        drop(running);
        let meeting_env = Env::new();
        let meeting = request_download_with(
            "sr",
            true,
            &meeting_env.registry,
            meeting_env.dir.path(),
            &|| true,
            |_| panic!("meeting refusal must precede dialog"),
            |_job| panic!("meeting refusal must precede transfer"),
        );
        let meeting = meeting.unwrap_err();
        assert_eq!(meeting.code, ErrorCode::MeetingRunning);
        assert_eq!(meeting.message, "A meeting is running.");
        assert_eq!(
            env.fetch.0.load(Ordering::SeqCst),
            0,
            "refusals and declined confirmation make no request"
        );
        assert_eq!(meeting_env.fetch.0.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_session_after_the_confirmation_stops_before_any_request() {
        let mut env = Env::new();
        env.policy
            .set_session_status(meeting_core::protocol::SessionStatus::Running);

        let error = env.download("sr", true, true).unwrap_err();
        assert_eq!(error.code, ErrorCode::MeetingRunning);
        assert_eq!(error.message, "A meeting is running.");
        assert_eq!(env.asked.get(), 1);
        assert_eq!(env.fetch.0.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_confirmed_download_answers_a_download_result() {
        let env = Env::new();
        let error = env.download("sr", true, true).unwrap_err();
        assert_eq!(error.code, ErrorCode::ModelError);
        assert_eq!(error.message, "Download failed: the connection failed.");
        assert_eq!(env.fetch.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_meeting_can_start_during_a_transfer_and_stops_the_download() {
        let registry = DownloadRegistry::default();
        let dir = TempDir::new();
        let baseline = crate::session::testing::Rig::new();
        let baseline_result = baseline.start().expect("the baseline start succeeds");
        let baseline_events = baseline.events.all();
        let baseline_journal = baseline.fake.journal.all();
        let rig = std::sync::Arc::new(crate::session::testing::Rig::new());
        let started = Arc::new(Mutex::new(None));
        let started_in_body = started.clone();
        let rig_for_body = rig.clone();
        let on_first_read: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            *started_in_body.lock().unwrap() = Some(rig_for_body.start());
        });
        let calls = Arc::new(AtomicU32::new(0));
        let reads = Arc::new(AtomicU32::new(0));
        let fetch = MeetingStartFetch {
            calls: calls.clone(),
            reads: reads.clone(),
            on_first_read,
        };
        let entry = model_store::entry_for("tr").unwrap();
        let pack = model_store::pack_of(entry);
        let pack_dir = dir.path().join(entry.pack);

        let result = request_download_with(
            entry.id,
            true,
            &registry,
            dir.path(),
            &|| rig.session.is_active(),
            |prompt| Some(native_confirm::confirmation_for_tests(&prompt.model_id)),
            |job| {
                run_transfer_with_live_policy(
                    job,
                    || rig.session.privacy_policy(),
                    |_| GuardedClient::new(fetch, StderrEgressLog::stderr()),
                )
            },
        );

        let actual_start = started
            .lock()
            .unwrap()
            .take()
            .expect("body read started a meeting");
        let actual_start = actual_start.expect("start_meeting succeeds during a download");
        assert_eq!(
            baseline_result, actual_start,
            "both starts return the same Ok shape"
        );
        assert_eq!(
            rig.events.all(),
            baseline_events,
            "start events match baseline"
        );
        assert_eq!(
            rig.fake.journal.all(),
            baseline_journal,
            "start journal matches baseline"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "meeting start prevents a second request"
        );
        assert_eq!(
            reads.load(Ordering::SeqCst),
            1,
            "the guarded body prevents another inner read"
        );
        for file in pack.files {
            assert!(!pack_dir.join(format!("{}.part", file.rel_path)).exists());
        }
        assert!(!pack_dir.join(".receipt.json").exists());
        let error = result.expect_err("the in-progress download reports the meeting stop");
        assert_eq!(error.code, ErrorCode::MeetingRunning);
        assert_eq!(error.message, "A meeting is running.");
        assert!(rig.session.is_active(), "the meeting remains started");
        assert!(!registry.is_running(entry.pack));
        rig.stop()
            .expect("stop the session started in the body reader");
        baseline.stop().expect("stop the baseline session");
    }

    fn shell_stop_during_blocked_request_returns_promptly(cancel: bool) {
        let registry = Arc::new(DownloadRegistry::default());
        let dir = TempDir::new();
        let models_dir = dir.path().to_path_buf();
        let rig = Arc::new(crate::session::testing::Rig::new());
        let gate = Arc::new(BlockedCall::new());
        let calls = Arc::new(AtomicU32::new(0));
        let fetch = BlockingFetch {
            gate: gate.clone(),
            calls: calls.clone(),
        };
        let worker_registry = registry.clone();
        let worker_rig = rig.clone();
        let worker = std::thread::spawn(move || {
            let policy_rig = worker_rig.clone();
            request_download_with(
                "tr",
                true,
                &worker_registry,
                &models_dir,
                &|| worker_rig.session.is_active(),
                |prompt| Some(native_confirm::confirmation_for_tests(&prompt.model_id)),
                move |job| {
                    run_transfer_with_live_policy(
                        job,
                        move || policy_rig.session.privacy_policy(),
                        |_| GuardedClient::new(fetch, StderrEgressLog::stderr()),
                    )
                },
            )
        });
        gate.wait_until_entered();
        let began = std::time::Instant::now();
        let start_result = if cancel {
            assert_eq!(request_cancel_download("tr", &registry), Ok(()));
            None
        } else {
            Some(
                rig.start()
                    .expect("the meeting starts while the request is blocked"),
            )
        };
        let result = worker.join().expect("download command thread returns");
        assert!(began.elapsed() < std::time::Duration::from_secs(2));
        if cancel {
            assert_eq!(result, Ok(()));
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.code, ErrorCode::MeetingRunning);
            assert_eq!(error.message, "A meeting is running.");
            assert!(start_result.is_some());
        }
        gate.release();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn download_model_returns_meeting_running_promptly_during_blocked_request() {
        shell_stop_during_blocked_request_returns_promptly(false);
    }

    #[test]
    fn request_cancel_download_returns_promptly_during_blocked_request() {
        shell_stop_during_blocked_request_returns_promptly(true);
    }

    #[cfg(not(feature = "demo-data"))]
    #[test]
    fn mock_app_start_meeting_stops_a_transfer_using_live_policy() {
        let folder = crate::session::testing::Folder::new();
        let app = tauri::test::mock_app();
        app.manage(crate::session::testing::session_with(folder.check()));
        let handle = app.handle().clone();
        let worker_handle = handle.clone();
        let dir = TempDir::new();
        let models_dir = dir.path().to_path_buf();
        let gate = Arc::new(BlockedCall::new());
        let calls = Arc::new(AtomicU32::new(0));
        let fetch = BlockingFetch {
            gate: gate.clone(),
            calls: calls.clone(),
        };
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let registry = DownloadRegistry::default();
            let result = request_download_with_app(
                &worker_handle,
                &registry,
                "tr",
                true,
                &models_dir,
                |prompt| Some(native_confirm::confirmation_for_tests(&prompt.model_id)),
                |_| GuardedClient::new(fetch, StderrEgressLog::stderr()),
            );
            let _ = result_tx.send(result);
        });
        gate.wait_until_entered();
        let args = crate::session::testing::start_args("speak", true);
        let began = std::time::Instant::now();
        let page = meeting::StartPage::of_new_request(&handle.state::<crate::session::Session>());
        let started = tauri::async_runtime::block_on(meeting::start_meeting(
            page,
            handle.clone(),
            args.mode,
            args.meeting_app_id,
            args.checks,
        ));
        let result = result_rx.recv_timeout(std::time::Duration::from_secs(1));
        let elapsed = began.elapsed();
        gate.release();
        worker.join().unwrap();
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "stop was slow"
        );
        started.expect("start_meeting starts the fake session");
        let error = result.expect("transfer stopped promptly").unwrap_err();
        assert_eq!(error.code, ErrorCode::MeetingRunning);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let refused = request_download_with_app(
            &handle,
            &DownloadRegistry::default(),
            "tr",
            true,
            dir.path(),
            |_| panic!("a running meeting must refuse before confirmation"),
            |_| GuardedClient::new(CountingFetch::default(), StderrEgressLog::stderr()),
        )
        .unwrap_err();
        assert_eq!(refused.code, ErrorCode::MeetingRunning);
        handle
            .state::<crate::session::Session>()
            .stop(&handle)
            .unwrap();
    }

    #[test]
    fn voices_share_one_folder() {
        let env = Env::new();
        let mut folders = Vec::new();
        for id in ["enV", "viV"] {
            request_download_with(
                id,
                true,
                &env.registry,
                env.dir.path(),
                &|| false,
                |prompt| Some(native_confirm::confirmation_for_tests(&prompt.model_id)),
                |job| {
                    folders.push(job.pack_dir);
                    Ok(())
                },
            )
            .unwrap();
        }
        assert_eq!(
            folders,
            [env.dir.path().join("voice"), env.dir.path().join("voice")]
        );
    }

    #[test]
    fn each_cause_has_one_sentence() {
        let causes = [
            (DownloadFailure::Connection, "the connection failed"),
            (
                DownloadFailure::ServerError,
                "the server answered with an error",
            ),
            (DownloadFailure::HostNotAllowed, "the host is not allowed"),
            (DownloadFailure::NotHttps, "the link does not use https"),
            (DownloadFailure::TooManyRedirects, "too many redirects"),
            (
                DownloadFailure::ChecksumMismatch,
                "the file did not match its checksum",
            ),
            (DownloadFailure::TooLarge, "the file is too large"),
            (DownloadFailure::DiskWrite, "the disk write failed"),
        ];
        let mut actual = Vec::new();
        for (cause, _) in causes {
            let env = Env::new();
            let result = request_download_with(
                "sr",
                true,
                &env.registry,
                env.dir.path(),
                &|| false,
                |_| Some(native_confirm::confirmation_for_tests("sr")),
                move |_| Err(ModelError::from(cause)),
            );
            let error = result.unwrap_err();
            actual.push((error.code, error.message));
        }
        let expected = causes
            .iter()
            .map(|(_, sentence)| {
                (
                    ErrorCode::ModelError,
                    format!("Download failed: {sentence}."),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);

        let env = Env::new();
        let raw_io = request_download_with(
            "sr",
            true,
            &env.registry,
            env.dir.path(),
            &|| false,
            |_| Some(native_confirm::confirmation_for_tests("sr")),
            |_| Err(ModelError::Io(std::io::Error::other("disk error"))),
        )
        .unwrap_err();
        assert_eq!(raw_io.code, ErrorCode::ModelError);
        assert_eq!(raw_io.message, "Download failed: the disk write failed.");
    }

    #[test]
    fn meeting_and_cancel_results() {
        let env = Env::new();
        let meeting = request_download_with(
            "sr",
            true,
            &env.registry,
            env.dir.path(),
            &|| false,
            |_| Some(native_confirm::confirmation_for_tests("sr")),
            |_| Err(ModelError::from(DownloadFailure::MeetingRunning)),
        );
        let cancel = request_download_with(
            "sr",
            true,
            &env.registry,
            env.dir.path(),
            &|| false,
            |_| Some(native_confirm::confirmation_for_tests("sr")),
            |_| Err(ModelError::from(DownloadFailure::Cancelled)),
        );
        let meeting = meeting.map_err(|error| (error.code, error.message));
        assert_eq!(
            (meeting, cancel),
            (
                Err((
                    ErrorCode::MeetingRunning,
                    "A meeting is running.".to_string()
                )),
                Ok(())
            )
        );
    }

    #[test]
    fn model_error_contract_fixture() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/ipc/ipc_error_model_error.json");
        let expected: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
        assert_eq!(expected["code"], "MODEL_ERROR");
        assert_eq!(
            expected["message"],
            "Download failed: the connection failed."
        );
        assert_eq!(
            serde_json::to_value(IpcError::new(
                ErrorCode::ModelError,
                "Download failed: the connection failed."
            ))
            .unwrap(),
            expected
        );
    }

    // ---- the dialog is asked once, after the checks ----

    #[test]
    fn the_dialog_is_asked_once_after_id_and_licence_with_name_host_and_size() {
        let env = Env::new();
        assert!(env.download("nope", true, true).is_err());
        assert!(env.download("sr", false, true).is_err());
        assert_eq!(env.asked.get(), 0, "no dialog for a refused request");
        let _ = env.download("enV", true, true);
        assert_eq!(env.asked.get(), 1, "exactly one dialog");
        let prompts = env.prompts.borrow();
        let prompt = &prompts[0];
        let entry = model_store::entry_for("enV").unwrap();
        let pack = model_store::pack_of(entry);
        assert_eq!(prompt.model_id, "enV");
        assert_eq!(prompt.title, "Download this model?");
        assert!(prompt.message.contains(entry.name), "{}", prompt.message);
        for host in model_store::pack_hosts(pack) {
            assert!(prompt.message.contains(&host), "{}", prompt.message);
        }
        assert!(
            prompt
                .message
                .contains(&native_confirm::format_size(model_store::pack_size_bytes(
                    pack
                ))),
            "{}",
            prompt.message
        );
    }

    // ---- a declined dialog changes nothing ----

    #[test]
    fn a_declined_dialog_makes_no_fetch_call_and_changes_nothing() {
        let env = Env::new();
        assert_eq!(env.download("enV", true, false), Ok(()));
        assert_eq!(env.asked.get(), 1);
        assert_eq!(env.fetch.0.load(Ordering::SeqCst), 0, "no fetch call");
        assert!(env.dir.is_empty(), "no file");
        assert_eq!(env.state_of("enV"), ModelState::Missing);
        assert!(!env.registry.is_running("voice"), "the pack is free again");
    }

    // ---- the webview flag is not a confirmation ----

    #[test]
    fn the_licence_flag_from_the_webview_is_not_a_confirmation() {
        for id in IDS {
            let env = Env::new();
            assert_eq!(env.download(id, true, false), Ok(()), "id {id:?}");
            assert_eq!(
                env.fetch.0.load(Ordering::SeqCst),
                0,
                "id {id:?}: no fetch call"
            );
        }
    }

    // ---- cancel ----

    #[test]
    fn cancel_stops_and_removes_the_partial_file() {
        let registry = DownloadRegistry::default();
        let dir = TempDir::new();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let result = std::thread::scope(|scope| {
            // Owned by this closure, so a failed assertion below drops the sender,
            // the transfer wakes with an error and the scope ends instead of hanging.
            let release_tx = release_tx;
            let download = scope.spawn(|| {
                request_download_with(
                    "enV",
                    true,
                    &registry,
                    dir.path(),
                    &|| false,
                    |prompt| Some(native_confirm::confirmation_for_tests(&prompt.model_id)),
                    move |job: TransferJob| {
                        std::fs::create_dir_all(&job.pack_dir).unwrap();
                        std::fs::write(job.pack_dir.join("voice.bin.part"), b"half").unwrap();
                        started_tx.send(()).unwrap();
                        // The test releases the transfer after it sent the cancel. A cancel
                        // that never reached the flag ends the test in failure, not in a hang.
                        release_rx.recv().unwrap();
                        if job.token.is_cancelled() {
                            Err(DownloadFailure::Cancelled.into())
                        } else {
                            Err(DownloadFailure::Connection.into())
                        }
                    },
                )
            });
            started_rx.recv().expect("the transfer started");
            let shown = mark_running_downloads(sample_models(), &registry);
            for id in ["enV", "viV"] {
                let model = shown.iter().find(|m| m.id == id).unwrap();
                assert_eq!(model.state, ModelState::Downloading, "{id}");
            }
            // The other id of the same pack cancels the transfer too.
            assert_eq!(request_cancel_download("viV", &registry), Ok(()));
            release_tx.send(()).unwrap();
            download.join().unwrap()
        });
        assert_eq!(result, Ok(()), "the waiting download returns Ok");
        assert!(
            !dir.path().join("voice/voice.bin.part").exists(),
            "the partial file is removed"
        );
        assert!(!registry.is_running("voice"));
        let shown = mark_running_downloads(sample_models(), &registry);
        let en = shown.iter().find(|m| m.id == "enV").unwrap();
        assert_eq!(en.state, ModelState::Missing);
    }

    #[test]
    fn cancel_edge_cases() {
        let registry = DownloadRegistry::default();
        for id in [
            "",
            "SR",
            "env",
            "mic",
            "sr ",
            "https://models.example.com/x.bin",
        ] {
            let err = request_cancel_download(id, &registry).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidInput, "id {id:?}");
            assert_eq!(err.message, format!("Unknown model: {id}."));
        }
        for id in IDS {
            assert_eq!(request_cancel_download(id, &registry), Ok(()), "id {id:?}");
        }
        // A cancel with nothing running does not poison the next download.
        let guard = registry.begin("voice").unwrap();
        assert!(!guard.token().is_cancelled());
    }

    #[test]
    fn a_cancel_while_the_dialog_is_open_neither_blocks_nor_starts_the_transfer() {
        let env = Env::new();
        let result = request_download_with(
            "enV",
            true,
            &env.registry,
            env.dir.path(),
            &|| false,
            |prompt| {
                // The registry is not locked while the dialog is open.
                assert!(env.registry.is_running("voice"));
                assert_eq!(request_cancel_download("enV", &env.registry), Ok(()));
                Some(native_confirm::confirmation_for_tests(&prompt.model_id))
            },
            |_job: TransferJob| panic!("a cancelled download must not start"),
        );
        assert_eq!(result, Ok(()));
        assert!(!env.registry.is_running("voice"));
    }

    // ---- one download per pack ----

    #[test]
    fn a_second_download_of_the_pack_is_refused() {
        let env = Env::new();
        let _running = env.registry.begin("voice").unwrap();
        for id in ["enV", "viV"] {
            let err = env.download(id, true, true).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidInput, "id {id:?}");
            assert_eq!(err.message, "Already downloading.");
        }
        assert_eq!(env.asked.get(), 0, "no dialog for a pack that runs");
        for id in ["enV", "viV"] {
            assert_eq!(env.state_of(id), ModelState::Downloading, "{id}");
        }
        assert_ne!(env.state_of("sr"), ModelState::Downloading);
        // Another pack is not blocked.
        assert_eq!(env.download("sr", true, false), Ok(()));
        assert_eq!(env.asked.get(), 1);
    }

    #[test]
    fn the_unknown_id_and_the_licence_come_before_the_running_check() {
        let env = Env::new();
        let _running = env.registry.begin("voice").unwrap();
        assert_eq!(
            env.download("nope", true, true).unwrap_err().message,
            "Unknown model: nope."
        );
        assert_eq!(
            env.download("enV", false, true).unwrap_err().message,
            "Accept the licence first."
        );
    }

    // ---- the licence flag ----

    #[test]
    fn download_without_licence_is_invalid_input_and_asks_nothing() {
        for id in IDS {
            let env = Env::new();
            let err = env.download(id, false, true).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidInput);
            assert_eq!(err.message, "Accept the licence first.");
            assert_eq!(env.asked.get(), 0, "id {id:?}");
            assert_eq!(env.fetch.0.load(Ordering::SeqCst), 0, "id {id:?}");
        }
    }

    #[test]
    fn download_of_an_unknown_id_is_invalid_input() {
        for id in ["", "SR", "env", "mic", "capture", "vmic", "sr-small", "sr "] {
            for accepted in [true, false] {
                let env = Env::new();
                let err = env.download(id, accepted, true).unwrap_err();
                assert_eq!(err.code, ErrorCode::InvalidInput, "id {id:?}");
                assert_eq!(err.message, format!("Unknown model: {id}."), "id {id:?}");
                assert_eq!(env.asked.get(), 0, "id {id:?}");
            }
        }
    }

    #[test]
    fn list_models_carries_the_table_licence_and_only_tr_is_non_commercial() {
        let env = Env::new();
        let listed = listed_models(&env.registry).unwrap();
        assert_eq!(listed.len(), 4);
        for model in &listed {
            let entry = model_store::entry_for(&model.id).unwrap();
            assert_eq!(model.licence, entry.licence, "{}", model.id);
            assert_eq!(model.non_commercial, entry.non_commercial, "{}", model.id);
            assert_eq!(model.non_commercial, model.id == "tr", "{}", model.id);
        }
    }

    #[test]
    fn acceptance_is_never_stored() {
        let env = Env::new();
        assert_eq!(env.download("enV", true, false), Ok(()));
        let err = env.download("enV", false, true).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
        assert_eq!(err.message, "Accept the licence first.");
        assert_eq!(env.asked.get(), 1, "the second call asked nothing");
    }

    #[test]
    fn the_check_of_a_request_returns_the_entry_of_the_table() {
        assert_eq!(check_download_request("sr", true).unwrap().id, "sr");
        assert_eq!(
            check_download_request("sr", false).unwrap_err().message,
            "Accept the licence first."
        );
        assert_eq!(
            check_download_request("x", false).unwrap_err().message,
            "Unknown model: x."
        );
    }

    // ---- the downloader inputs ----

    #[test]
    fn the_download_policy_allows_every_pinned_host_and_no_other() {
        let policy = download_policy();
        for host in model_store::pinned_hosts() {
            assert!(policy.check_model_download(host).is_ok(), "{host}");
        }
        assert!(policy
            .check_model_download("elsewhere.example.org")
            .is_err());
    }

    #[test]
    fn transfer_uses_the_current_policy_after_the_client_is_built() {
        let mut initial = download_policy();
        initial.allow_model_host("second.example.net").unwrap();
        let current = Arc::new(Mutex::new(initial.clone()));
        let fetch = RevokingFetch {
            policy: current.clone(),
            calls: AtomicU32::new(0),
        };
        let entry = model_store::entry_for("sr").unwrap();
        let temp = TempDir::new();
        let job = TransferJob {
            entry,
            confirmation: native_confirm::confirmation_for_tests(entry.id),
            token: CancelToken::default(),
            pack_dir: temp.path().join(entry.pack),
        };

        let result = run_transfer_with_live_policy(
            job,
            {
                let current = current.clone();
                move || current.lock().unwrap().clone()
            },
            |client_policy| {
                assert!(
                    client_policy
                        .check_model_download("second.example.net")
                        .is_ok(),
                    "the initial client policy allows the redirect host"
                );
                GuardedClient::new(fetch, StderrEgressLog::stderr())
            },
        );

        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("the host is not allowed"),
            "the redirect must be checked against the revoked current policy"
        );
    }

    #[test]
    fn the_models_folder_is_under_the_home_application_support_folder() {
        assert_eq!(
            models_dir_in(Path::new("/Users/someone")),
            Path::new("/Users/someone/Library/Application Support/Interlo/models")
        );
    }

    #[test]
    fn only_an_absolute_home_gives_a_models_folder() {
        use std::ffi::OsString;
        assert_eq!(
            models_dir_from_home(Some(OsString::from("/Users/someone"))),
            Some(PathBuf::from(
                "/Users/someone/Library/Application Support/Interlo/models"
            ))
        );
        assert_eq!(
            models_dir_from_home(Some(OsString::from("relative/home"))),
            None
        );
        assert_eq!(models_dir_from_home(Some(OsString::new())), None);
        assert_eq!(models_dir_from_home(None), None);
    }

    #[test]
    fn the_transfer_gets_the_pack_folder_under_the_models_folder() {
        let env = Env::new();
        let seen: RefCell<Option<(PathBuf, String)>> = RefCell::new(None);
        let _ = request_download_with(
            "viV",
            true,
            &env.registry,
            env.dir.path(),
            &|| false,
            |prompt| Some(native_confirm::confirmation_for_tests(&prompt.model_id)),
            |job: TransferJob| {
                *seen.borrow_mut() = Some((
                    job.pack_dir.clone(),
                    job.confirmation.model_id().to_string(),
                ));
                Err(DownloadFailure::Connection.into())
            },
        );
        let (dir, confirmed) = seen.take().unwrap();
        assert_eq!(dir, env.dir.path().join("voice"));
        assert_eq!(confirmed, "viV");
    }

    #[test]
    fn a_url_as_the_model_id_is_invalid_input_and_asks_nothing() {
        let env = Env::new();
        for id in [
            "https://models.example.com/x/y/model.onnx",
            "http://example.com/model.bin",
            "file:///tmp/model.bin",
            "../sr",
            "sr/../tr",
        ] {
            let err = env.download(id, true, true).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidInput, "id {id:?}");
            assert_eq!(err.message, format!("Unknown model: {id}."));
            let err = request_cancel_download(id, &env.registry).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidInput, "cancel id {id:?}");
        }
        assert_eq!(
            env.asked.get(),
            0,
            "no dialog for an id that is not in the table"
        );
        assert_eq!(env.fetch.0.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_table_carries_the_licence_data_of_the_fixture() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/ipc/model_info_list.json");
        let fixture_models: Vec<ModelInfo> =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let shell: Vec<(String, String, bool)> = model_store::entries()
            .iter()
            .map(|e| (e.id.to_string(), e.licence.to_string(), e.non_commercial))
            .collect();
        let expected: Vec<(String, String, bool)> = fixture_models
            .into_iter()
            .map(|m| (m.id, m.licence, m.non_commercial))
            .collect();
        assert_eq!(shell, expected);
    }

    #[test]
    fn model_info_serializes_licence_fields_in_camel_case() {
        let json = serde_json::to_value(&sample_models()[1]).unwrap();
        assert_eq!(
            json["licence"],
            "Apache-2.0. Training data is CC BY-NC-SA: non-commercial use only"
        );
        assert_eq!(json["nonCommercial"], true);
    }

    /// Every variant of `SetupItemId`. The match has no wildcard, so a new variant
    /// does not compile until it is listed here.
    fn all_setup_items() -> [SetupItemId; 8] {
        let all = [
            SetupItemId::Mic,
            SetupItemId::Capture,
            SetupItemId::Vmic,
            SetupItemId::Phones,
            SetupItemId::Sr,
            SetupItemId::Tr,
            SetupItemId::EnV,
            SetupItemId::ViV,
        ];
        for item in all {
            match item {
                SetupItemId::Mic
                | SetupItemId::Capture
                | SetupItemId::Vmic
                | SetupItemId::Phones
                | SetupItemId::Sr
                | SetupItemId::Tr
                | SetupItemId::EnV
                | SetupItemId::ViV => {}
            }
        }
        all
    }

    #[test]
    fn the_id_check_reads_the_table_not_the_setup_enum() {
        let fake = [model_store::ModelEntry {
            id: "fake-model",
            name: "Fake",
            licence: "Test",
            non_commercial: false,
            pack: "none",
        }];
        assert!(
            require_in(&fake, "fake-model").is_ok(),
            "an id of the table is known"
        );
        assert!(
            require_in(&fake, "sr").is_err(),
            "an id that is not in the table is unknown"
        );
        for item in all_setup_items().into_iter().filter(|i| i.is_model()) {
            let json = serde_json::to_value(item).unwrap();
            let id = json.as_str().unwrap();
            assert!(require_entry(id).is_ok(), "{id} has no entry in the table");
        }
    }

    #[test]
    fn table_ids_equal_the_models_group_of_setup_item_id() {
        let table: Vec<&str> = model_store::entries().iter().map(|e| e.id).collect();
        let setup: Vec<String> = sample_setup_status()
            .items
            .iter()
            .filter(|i| i.group == SetupGroup::Models)
            .map(|i| {
                serde_json::to_value(i.id)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(table, setup);
        for id in &table {
            let parsed: SetupItemId = serde_json::from_value(serde_json::json!(id)).unwrap();
            assert!(parsed.is_model(), "{id} is not a models-group id");
        }
    }
}
