# Architecture (code map)

This file maps the decided architecture to the code. The full architecture page
(diagrams, routing, states) is linked in [decisions.md](decisions.md).

## Process model

One app process. The Rust core runs inside the Tauri shell. Engines run on worker
threads with ONNX Runtime in process; a helper process only if the M0-19 memo
shows a model cannot load in process (D-14). The UI is a webview that talks to
the core through typed commands and event channels only. The device list reads
the system audio tool as one short-lived child process with a reader thread, and
stops it after 5 seconds.

```text
Meeting app audio --(process tap, or 2ch virtual device)--> audio-io --> engine-host
Owner microphone ---------------------------------------->  audio-io --> engine-host
engine-host --> meeting-core (coordinator) --> store (journal) / summary-jobs
engine-host --> playback (queue, mixer) --> audio-io --> virtual microphone (16ch) --> meeting app
                                                     --> owner's headphones
meeting-core --(events)--> apps/desktop (Tauri bridge) --(channels)--> apps/ui
```

`apps/desktop` also depends on `playback`, only for `playback::Direction`: the
wire type `ipc::Direction` converts to and from it (ADR 0020). It depends on
`audio-io` for the readiness probe behind `check_setup` (M1-41): the shell maps the
report to the IPC status and runs the probe on a blocking thread. Overlapping calls
share one run, and no microphone is opened while a session runs. It depends on
`engine-host` for the speech chain, and on `model-store` for the pack check: the
one session of the app (`src/session/`) refuses or accepts a start, checks the
`asr` and `translation` packs, loads the speech detector, the recognizer and the
translator, opens the microphone through `audio-io`, hands the
samples to the chain and records its status in the privacy policy. The sample flow
of the `demo-data` feature uses `MeetingState` in place of the session.

The shell also depends on `store` for the database. At start, in every build,
`src/data_store.rs` opens `~/Library/Application Support/Interlo/interlo.db` and
keeps the open store. No command reads it yet. A database that does not open stays
as it is; the app starts without it and logs one line with a code.

## Crates

| Crate | Owns | Threads | Must never |
|---|---|---|---|
| meeting-core | Protocol, session states, coordinator (line state), policy gate, guarded streaming client (`GuardedClient`) and the only ureq transport | One actor task for the coordinator | Store audio; rewrite a final line; let text leave the Mac by default; bypass the guard |
| audio-io | Devices, device list and setup report (eight items, typed fixes, Bluetooth warning), readiness probe (microphone permission by a short open, macOS version, tap fact), capture plan (process tap, then 2ch virtual device, else refuse), pure topology planner (`plan_topology`), microphone capture, callback guards, output, ring buffers, resampling | Real-time callback plus one router thread; a short reader thread while the device list runs; a `mic-probe` worker for the microphone check, which can outlive the call while a system dialog is open | Allocate, lock or log in the callback; block capture when a consumer is slow |
| engine-host | Engine traits (Vad, Recognizer, Translator, Synthesizer, SpeakerId, Summarizer), registry checked by the privacy policy at registration and at every use, test mocks (feature `mock`), segmenter, language gate, the voice activity adapter (`OnnxVad`, in process) and its start and end events (`SpeechDetector`), the recognition adapter (`OnnxRecognizer`, in process: one call takes one slice of speech, 0.1 s to 30 s long, and returns its Vietnamese text), the span rules (`utterance`: lead-in, cut at 15 s, minimum length) and the one speech chain (`live_chain`: samples from a source the shell passes in, to captions, delay, p50 and p95; `cancel` starts no new work and does not wait, `stop` also waits for a sink call that runs; it does not depend on `audio-io`), the translation adapter (`OnnxTranslator`, in process: one call takes one Vietnamese text and returns its English text), the voice adapter (`OnnxSynthesizer`, in process: one call takes one English text and returns the whole sentence as mono samples at the rate that `sample_rate` reports, 48000 Hz; it refuses a text longer than its limit and never returns a part of a sentence) | Per session a reader thread (runs the detector), a recognition thread (runs the recognizer), and a translation thread (translates lines in order, retries once; a panic stops translation only) | Open a network connection; hand out an engine the policy refuses; send anything of a session after its stop |
| playback | Single playback queue, pitch-preserving speed-up of 1.10x while catching up, play once per segment, unplug hold, mixer and ducking | Real-time callback for the mix | Cut, skip or reorder a segment; send the partner's original audio into the meeting |
| store | The one database file: schema version and migrations, journal, projections, full-text index, cascade delete and its cleanup | One writer, background reads; the journal writes through the store connection | Store audio; rewrite a final line; change the content of a database that it refuses |
| summary-jobs | Job queue (3 attempts, retry 30 s and 60 s, 3-minute lease), citation check, question answerer | Background task | Replace good notes with a bad reply; keep a point without evidence line ids |
| model-store | Compiled-in model table, owner-confirmed pack downloads through the guard, HTTPS and per-redirect host checks, size caps, checksums, `.part` staging, receipts, cancel/meeting stop, and disk checks (`check_pack`, SHA-256, no symlink, one owner) | Background download task | Run a model that failed its checksum; download without the owner's click; follow a symlink or unpinned redirect |
| settings | Settings values, when each applies, hotkey map and conflict check | UI thread through the bridge | Store API keys outside the Keychain; accept a system key |
| diagnostics | Log events, timings, error codes, redacted export | Background writer | Write transcript text unless debug logs are on |
| workspace-notes | Notes (one tag), tasks, drafts from meetings, export, auto-delete (E1) | One store writer | Send notes or tasks to a network service |
| quick-actions | Translate, fix grammar, save note; guard; preview, then paste only after Enter (E2, D-45) | Hotkey thread; engine call on a worker | Read a password field; log keystrokes; paste without Enter |
| updater (planned, M4-15; the code location is decided in that task) | Update check, background download, signature check with the updater's own key, the "Restart to update" state (D-61, ADR 0015) | Background task | Check or download while a meeting runs; restart the app during a meeting; send more than the request for the manifest file; install an update with a wrong signature; open a connection outside the policy-owned client |
| driver installer (planned, M1; the code location is decided in that task) | One-press install of the virtual audio driver: native confirmation, pinned download, SHA-256 check, administrator prompt, device wait, loopback test (D-69, ADR 0016) | Background task; the shell shows the dialogs | Bundle or redistribute the installer; take a URL from the webview; run an installer that failed its hash; see the administrator password |
| integration-tests | Cross-crate tests only: capture, journal replay, pipeline, records, settings, meeting delete down to the file bytes | Test threads | Ship code, or hold logic that belongs to a crate |
| interlo-desktop (apps/desktop/src-tauri) | Tauri bridge: commands for control, channels for streams; the one session (start, stop, load, capture, policy status) and the check of the model files at launch; opens the database at start; stops an active session when the main page starts loading | Async handlers; slow session work on blocking threads | Send settings or keys to the webview; allow broad capabilities; load a model file that failed its check; allow a download during a session |

## Audio adapter boundary

The engine reaches audio through two traits in `audio-io` (D-167), so a source
or a sink can change without a change in the engine or in the playback queue.

`plan_topology` is a pure planner for the roles used by a meeting mode: microphone,
capture, voice output and listening. A chosen device is never replaced. Without a
chosen capture device, capture prefers direct capture then the 2ch route; voice
output uses the 16ch route. No two of the four roles may share a virtual device,
and route devices cannot be the microphone or listening device. An unrecognised
listening output is refused except in mode Listen with direct capture, where it
passes. Every refusal reports all missing or unsafe assignments.

```text
CaptureSource (process tap, 2ch virtual device, later others)
  --push_slice--> ring buffer --> chain --write_frames--> AudioOutput
                                                (virtual microphone, headphones, ...)
```

- **Source contract (`CaptureSource: Send`).** `start` takes the ring producer.
  The source pushes mono f32 at `TARGET_SAMPLE_RATE` with `push_slice` only,
  from any thread; a source that captures at another rate converts inside
  itself. `start` returns without waiting for the consumer, and a full ring drops
  the newest samples and counts them. `start` on a source that cannot run
  returns a `CaptureError`. After `stop` returns, the source pushes nothing
  more. A real-time callback allocates nothing: rate conversion uses scratch
  space set up before `start`.
- **Sink contract (`AudioOutput: Send`).** `write_frames` returns how many
  frames it took, fewer than given is allowed, and the caller writes the rest
  again. A non-empty write that takes nothing returns `OutputError::Stalled`,
  never `Ok(0)`; the caller owns the retry policy. `write_frames` runs on a
  control-side worker thread, never in an audio callback. `flush` ends a stream.
- **Adapters now.** The process tap and the 2ch virtual device are the two
  decided routes (`capture_plan`). The microphone is a third source,
  `MicCapture` (M1-06): it opens an input device by exact name, mixes it down to
  mono and converts it to 16 kHz inside the audio callback, and pushes to the
  ring. The callback runs inside `realtime::section`; a debug build counts an
  allocation (`GuardAllocator`) or an `RtMutex` lock made there. The process tap
  is still a placeholder (M1-34).
- **A new source** is one implementer of `CaptureSource`, one `CaptureMethod`
  variant and one line in `capture_plan`. The engine and the playback queue do
  not change.
- **Playback side.** `SegmentPlayer` stays in `playback`; it carries no samples
  and `playback` has no audio backend. A player returns `Ok` only after it took
  the whole sentence; a sentence that is not marked played, after an error or a
  hold under 30 s, is offered again, to be played from its start. The queue
  passes the speed of each segment: 1.10 from the moment more than 2 s of audio
  waits behind the front segment until nothing waits behind it, otherwise 1.0.
  `playback::speed_up` changes the samples of one segment to that speed with the
  pitch kept; it allocates, so a player calls it on the control side. A player
  that writes to an `AudioOutput` is the next step (M1-08, M1-12).
- `crates/audio-io/tests/adapter_boundary.rs` swaps fake sources and sinks
  behind the two traits and checks the chain output on a fixture.

## UI features (apps/ui/src/features)

Rows say what exists in the skeleton. Text marked "planned" is not built yet.

| Feature | Screen |
|---|---|
| shell and navigation | Sidebar Home, Live meeting, Meetings, Setup with badges (Live dot while running, Meetings count, Setup missing-count badge); back-to-Meetings chip; Settings sheet (five pages) from the Settings button and Cmd+comma. Planned; the wireframe is the spec (D-62) |
| command bar | Cmd+K palette: filter as you type, Enter runs the first item, Esc closes; go-to items, start and stop, settings, mute, partner voice, subtitle bar, compact window, appearance, language pair, one "Open <meeting title>" per saved meeting. Planned, M4 |
| home | Ready card, recent meetings. The mode switch lives on Live today. Planned (D-67): greeting, readiness, mode picker, Start meeting, Review setup, This Mac card, Recent meetings; E1 adds a Today section above Recent meetings |
| setup | Virtual microphone group, Models group, permissions, check and finish |
| live | Mode switch, mute and pause controls, status, captions. Two direction lanes, partners and notes are planned |
| meetings | History list and title search. Filters and delete are planned |
| meeting-detail | Overview, summary status (generating, ready, failed), transcript. Notes, action items and export are planned |
| settings | General, models; voices, vocabulary and hotkeys tabs are static until their commands exist |
| workspace | Daily workspace: today, notes, search (E1). The tasks tab is a placeholder |
| quick-actions | Preview panel for translate, grammar, save note (E2) |
| subtitle-bar | Latest caption line (source and translation) over the meeting; a partner-only filter is planned |
| compact-panel | Small window with captions and stop. Transcript, notes and mute are planned |

## Meeting controls

- **Pause** (D-65). Stops translation in both directions. Partners hear silence,
  the clock stops, captions and audio are held. Resume continues. Stop works
  while paused. Off mode is different: no translation, no captions, no voice,
  and the meeting is still saved (D-64).
- **Language pair** (D-63). The top bar shows SPEAKS and HEARS and a swap
  button. v1 supports Vietnamese and English only. Swap reverses the direction of
  both chains: the owner speaks English and hears Vietnamese.
- **Replay** (D-66). The Play button on a transcript line re-speaks the stored
  text with the current voice. No audio is stored.

## Network use (egress rule)

Network only for a model download or a driver installer download the owner
starts, and the update check outside meetings (guardrail 1, D-61, D-69). Every
call goes through the policy-owned client, `GuardedClient` in `crates/meeting-core/src/egress.rs` (ADR 0007); the model host, the update
host and the driver host are on the policy allow list. The guard refuses every request
while a meeting session is active, a paused one included (D-192), and logs each refusal
with an error code only. The update check sends
only the request for the manifest file.

Updater flow (ADR 0015):

```text
app start or every 24 h, or "Check for updates"
  -> meeting running? yes: do nothing (check later)
  -> fetch the manifest (policy client)
  -> newer version? no: stop
  -> "Update automatically" off: tell that a new version exists, download nothing
  -> download in the background (never while a meeting runs)
  -> verify the signature with the updater's own key; wrong signature: refuse
  -> show "Restart to update" (the app never restarts while a meeting runs)
```

Driver installer flow (ADR 0016), one press of Install at Setup:

```text
native confirmation (name, source, size)
  -> download from the pinned URL (policy client)
  -> check SHA-256 against the manifest; mismatch: refuse, nothing runs
  -> run the installer with the macOS administrator prompt
  -> wait up to 15 s for the device
  -> loopback test phrase, then run the setup check again
  -> say in plain words if an audio service restart or a restart of the Mac is needed
```

## Data model

Tables: meetings, utterances, speakers, summaries, insights, notes, tags, tasks,
jobs, models, settings, the journal events table, the migration records
(`schema_migrations`) and the notes full-text index. All are in one SQLite file
that `store` owns (D-134). Deleting a meeting removes its rows (cascade) and its
journal rows in one transaction, then rebuilds the notes index and the file and
truncates the log, so the deleted text stays in none of them (ADR 0008, D-193). Notes created in a meeting
are deleted with it. Daily notes not tied to a meeting stay. Confirmed tasks stay
with the meeting link cleared; unconfirmed drafts from that meeting are deleted
(D-46, D-53).

Database and time rules (D-59, ADR 0013; D-193, ADR 0023):

- The store sets `PRAGMA user_version` and applies the numbered migrations in
  `crates/store/migrations/` when it opens the file. It opens a newer database
  when every newer migration is additive, and refuses any other without a change
  of its content.
- Every schema change is a new migration. Migration 1 is not edited.
- Dates and times are stored as UTC milliseconds and shown and exported in the
  user's local time zone at the moment of use.
- `Store::conn()` becomes crate-private before E1 (task E1-01).

Models: the model manager in `crates/model-store` downloads from a pinned
manifest (URL and SHA-256), shows progress on `models://progress`, and stores
files under `~/Library/Application Support/Interlo/models` (ADR 0012).

## Start checks

Two layers (D-44, ADR 0009). Layer 1 is readiness: `check_setup` sets `canStart`
from the microphone, meeting-audio capture, the virtual microphone and the four
models. Layer 2 is the per-meeting checklist that the owner confirms at every
Start: headphones, meeting app microphone, meeting app and routing.
`start_meeting` refuses with `SETUP_INCOMPLETE` or `START_CHECK_FAILED`.

## Build order

M0b shell first, then M1 (outgoing chain), M2 (incoming chain, speakers, mixer),
M3 (records, summary, history), M4 (settings, subtitle bar, signing), then E1 and
E2 in the same v1 release (D-43).
