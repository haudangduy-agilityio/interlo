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

The arrow from `engine-host` to `playback` goes through the shell: `engine-host`
depends on neither `playback` nor `audio-io`. The virtual microphone path is not
built; the [voice path](#voice-path) ends in the owner's headphones.

`apps/desktop` also depends on `playback`, for the voice player of the session and
for `playback::Direction`: the wire type `ipc::Direction` converts to and from it
(ADR 0020). It depends on
`audio-io` for the readiness probe behind `check_setup` (M1-41): the shell maps the
report to the IPC status and runs the probe on a blocking thread. Overlapping calls
share one run, and no microphone is opened while a session runs. It depends on
`engine-host` for the speech chain, and on `model-store` for the pack check: the
one session of the app (`src/session/`) refuses or accepts a start, checks the
`asr`, `translation` and `voice` packs, loads the speech detector, the recognizer,
the translator and the voice engine, opens the microphone and then the headphone
output through `audio-io`, hands the samples to the chain, passes the voice of each
sentence to the player and records its status in the privacy policy. The sample flow
of the `demo-data` feature uses `MeetingState` in place of the session.

The shell also depends on `store` for the database. At start, in every build,
`src/data_store.rs` opens `~/Library/Application Support/Interlo/interlo.db` and
keeps the open store. No command reads it yet, but a running session writes its
journal into it: the caption feed (`src/session/feed.rs`) hands every fact of the
speech chain to the caption recorder of `meeting-core`, which has the coordinator apply
it and appends only the applied events through `StoreLog` (the journal writer, behind
the store lock, on the chain thread; the session id is the meeting id). The screen event
of a line is built from the coordinator's caption of that line and leaves in one batch
per 50 ms window. A journal that fails keeps the meeting running and warns once. A
database that does not open stays as it is; the app starts without it and logs one line
with a code.

## Crates

| Crate | Owns | Threads | Must never |
|---|---|---|---|
| meeting-core | Protocol, session states, coordinator (line state), caption recorder (`CaptionRecorder`: chain facts to protocol events, applied by the coordinator, then appended to an `EventLog`; a refused event takes no sequence number), policy gate, guarded streaming client (`GuardedClient`) and the only ureq transport | One actor task for the coordinator | Store audio; rewrite a final line; let text leave the Mac by default; bypass the guard |
| audio-io | Devices, device list and setup report (eight items, typed fixes, Bluetooth warning), readiness probe (microphone permission by a short open, macOS version, tap fact), capture plan (process tap, then 2ch virtual device, else refuse), pure topology planner (`plan_topology`), microphone capture, callback guards, output traits, the default-headphones rule, headphone output, ring buffers, resampling (also of a whole sentence for an output) | Real-time callbacks (microphone, headphone output) plus one router thread; a short reader thread while the device list runs; a `mic-probe` worker for the microphone check, which can outlive the call while a system dialog is open | Allocate, lock or log in a callback; block capture when a consumer is slow; open the output that follows the system default, or move the sound to another device (ADR 0025) |
| engine-host | Engine traits (Vad, Recognizer, Translator, Synthesizer, SpeakerId, Summarizer), registry checked by the privacy policy at registration and at every use, test mocks (feature `mock`), segmenter, language gate, the voice activity adapter (`OnnxVad`, in process) and its start and end events (`SpeechDetector`), the recognition adapter (`OnnxRecognizer`, in process: one call takes one slice of speech, 0.1 s to 30 s long, and returns its Vietnamese text), the span rules (`utterance`: lead-in, cut at 15 s at a quiet point of the last 2 s with the exact cut as the fallback; the search values are starting values; minimum length) and the one speech chain (`live_chain`: samples from a source the shell passes in, to captions, delay, p50 and p95; `cancel` starts no new work and does not wait, `stop` also waits for a sink call that runs; it does not depend on `audio-io`), the translation adapter (`OnnxTranslator`, in process: one call takes one Vietnamese text and returns its English text), the voice adapter (`OnnxSynthesizer`, in process: one call takes one English text and returns the whole sentence as mono samples at the rate that `sample_rate` reports, 48000 Hz; it refuses a text longer than its limit and never returns a part of a sentence) | Per session a reader thread (runs the detector), a recognition thread (runs the recognizer), a translation thread (translates lines in order, retries once; a panic stops translation only), and a voice thread (`live_voice`: makes the voice of translated lines in order, retries once; a panic stops the voice only) | Open a network connection; hand out an engine the policy refuses; send anything of a session after its stop; let a slow voice call hold back text; keep sound that it passed on or dropped; log sentence text |
| playback | Single playback queue, pitch-preserving speed-up of 1.10x while catching up, play once per segment, unplug hold, voice player (`VoicePlayer`: speaks the queue on a listening output, level limit, lost-output rule), mixer and ducking | No thread of its own: all of it runs on the control side, and the shell ticks the voice player; the real-time callback of the mix is not built | Cut, skip or reorder a segment while the session runs and the output works; write to a lost or closed output; send the partner's original audio into the meeting |
| store | The one database file: schema version and migrations, journal, projections, full-text index, cascade delete and its cleanup, caption corrections (append-only side table; the effective transcript puts the newest correction of a line over its saved text; a stale-summary check) | One writer, background reads; the journal writes through the store connection | Store audio; rewrite a final line; change the content of a database that it refuses |
| summary-jobs | Job queue (3 attempts, retry 30 s and 60 s, 3-minute lease), citation check, question answerer; the summary input is the effective transcript (corrected text, same line ids) | Background task | Replace good notes with a bad reply; keep a point without evidence line ids |
| model-store | Compiled-in model table, owner-confirmed pack downloads through the guard, HTTPS and per-redirect host checks, size caps, checksums, `.part` staging, receipts, cancel/meeting stop, and disk checks (`check_pack`, SHA-256, no symlink, one owner); request-phase calls run on a worker and are discarded on stop (a stop between the worker's last check and the send lets that one request go out; once the stop is seen its answer is discarded and reaches no file), while a stop during body reading takes effect when that read returns | Background download task | Run a model that failed its checksum; download without the owner's click; follow a symlink or unpinned redirect |
| settings | Settings values, when each applies, hotkey map and conflict check | UI thread through the bridge | Store API keys outside the Keychain; accept a system key |
| diagnostics | Log events, timings, error codes, redacted export | Background writer | Write transcript text unless debug logs are on |
| workspace-notes | Notes (one tag), tasks, drafts from meetings, export, auto-delete (E1) | One store writer | Send notes or tasks to a network service |
| quick-actions | Translate, fix grammar, save note; guard; preview, then paste only after Enter (E2, D-45) | Hotkey thread; engine call on a worker | Read a password field; log keystrokes; paste without Enter |
| updater (planned, M4-15; the code location is decided in that task) | Update check, background download, signature check with the updater's own key, the "Restart to update" state (D-61, ADR 0015) | Background task | Check or download while a meeting runs; restart the app during a meeting; send more than the request for the manifest file; install an update with a wrong signature; open a connection outside the policy-owned client |
| driver installer (planned, M1; the code location is decided in that task) | One-press install of the virtual audio driver: native confirmation, pinned download, SHA-256 check, administrator prompt, device wait, loopback test (D-69, ADR 0016) | Background task; the shell shows the dialogs | Bundle or redistribute the installer; take a URL from the webview; run an installer that failed its hash; see the administrator password |
| integration-tests | Cross-crate tests only: capture, journal replay, pipeline, records, settings, meeting delete down to the file bytes | Test threads | Ship code, or hold logic that belongs to a crate |
| interlo-desktop (apps/desktop/src-tauri) | Tauri bridge: commands for control, channels for streams; the one session (start, stop, load, capture, headphone output, voice events, policy status), the test phrase of the Setup screen (voice engine alone, default headphones only, cut by a Start) and the check of the model files at launch; opens the database at start; stops an active session when the main page starts loading and refuses a start that asked before that load | Async handlers; slow session work on blocking threads; per session a player thread that ticks the voice player; per test phrase a player thread and a timer thread that closes its output | Send settings or keys to the webview; allow broad capabilities; load a model file that failed its check; allow a download during a session; play the voice on a device that failed the headphones check, or after the session ended |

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
  --push_slice--> ring buffer --> chain
chain --(voice samples, through the shell)--> player --write_frames--> AudioOutput
                                                (headphones; virtual microphone later)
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
- **Listening contract (`ListeningOutput: AudioOutput`).** An output the owner
  listens on also reports its `sample_rate`, the device frames that took a written
  sample (`frames_taken`), the frames played as silence (`silent_frames`) and
  whether it is lost (`failed`).
- **Headphone output.** `HeadphoneOutput` opens one output device by its exact
  name from the device list and refuses a missing or repeated name; it never asks
  the audio library for the default output (ADR 0025). `default_headphones` gives
  the name: the default output when its kind is headphones. The caller writes into
  a ring of at least 100 ms (starting value). The callback (`output_callback`)
  moves the samples to the first two channels, plays and counts silence when the
  ring is empty, and runs inside `realtime::section`. A lost device or a changed
  sample rate marks the output as failed; nothing reconnects. `flush` does
  nothing here: dropping the output cuts the sound.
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
- **Playback side.** `playback` has no audio backend of its own. It depends on
  `audio-io` for `ListeningOutput` and for the sentence resampling
  (`resample_sentence`). `SegmentPlayer` stays in `playback`; it carries no
  samples. A `SegmentPlayer` returns `Ok` only after it took
  the whole sentence; a sentence that is not marked played, after an error or a
  hold under 30 s, is offered again, to be played from its start. The queue
  passes the speed of each segment: 1.10 from the moment more than 2 s of audio
  waits behind the front segment until nothing waits behind it, otherwise 1.0.
  `playback::speed_up` changes the samples of one segment to that speed with the
  pitch kept; it allocates, so a player calls it on the control side.
  `VoicePlayer` is the player that writes to an output: it takes the queue with
  `peek_next` and `mark_played`, not through `SegmentPlayer`. A player for the
  virtual microphone is not built.
- `crates/audio-io/tests/adapter_boundary.rs` swaps fake sources and sinks
  behind the two traits and checks the chain output on a fixture.

## Voice path

The English voice of each translated sentence goes to the owner's headphones
(outgoing direction, ADR 0025).

```text
recognition thread -> translation thread -> voice thread (engine-host)
                                              | ChainSink::speech(line, ended_ms, samples)
                                              v
                              shell: forward to a channel (never blocks)
                                              v
                      player thread (shell): playback::VoicePlayer
                        PlaybackQueue -> speed_up -> resample -> level limit
                                              | write_frames
                                              v
                      audio_io::HeadphoneOutput -> ring -> output callback -> device
```

- **Voice thread.** One call per translated line, in order, and one retry for a
  call that fails or gives no sound. A panic gets no retry: the chain reports
  `voice_stopped` once, makes no further voice call and the next Start loads the
  engines again. `LiveChain::voice_off` stops further calls after a lost output.
- **Player.** `VoicePlayer` has no thread and no clock; the player thread ticks it
  about every 5 ms. A sentence starts after the output took the whole sentence
  before it. Its output audio is the speed of the queue at that moment, then the
  rate of the device, then the level limit (a peak above full scale turns the whole
  sentence down). From the first sound of a sentence on, each tick that it plays
  prepares one step of the speed-up of the next one. A sentence is marked played
  when the output took its last sample.
- **Delay.** The player reports the first sample that the output takes. The shell
  hands the delay to `LiveChain::record_voice`, which sends the latency report.
- **Lost output.** The output reports a failure, or takes no sample for 5 s while
  a sentence is playing. The player closes it and reports `OutputLost`; the playing
  sentence and every waiting and later one are not spoken. Nothing is held or
  replayed, and the hold of the queue is not used.
- **Crashed player.** The shell catches a panic of the player thread, also one raised
  while a report is delivered. That thread closes the output. The shell then stops
  further voice calls, marks the waiting and playing lines and every later one as not
  spoken and sends the `English voice stopped` warning, once per session. Captions and
  translation continue. A line counts as playing until the last reading of the output
  shows its last frame taken; a line that ended keeps its delay. A line changes its
  state in the shell only after its event went out, so a crash inside a report still
  ends that line.
- **Session end.** Closing the player drops the output before the call returns, so
  the playing sentence is cut. Stop marks the session closed and drops the output
  under the phase lock. It never joins the player thread there: that thread takes
  the chain gate and then the phase lock. `record_voice` takes the chain gate, so it
  is never called inside a sink call or under the phase lock.
- **Test phrase.** The Setup button (`play_test_phrase`, TASK-289) runs only while no
  session exists. It checks the voice pack, loads the voice engine alone into its own
  registry (the privacy policy admits it there and again at the call), makes one fixed
  English sentence, reads the device list and opens the default output only when it is
  headphones. The sentence goes through the same player as a meeting sentence, on its
  own player thread. A timer thread closes the output 0.5 s after the sentence; the
  answer's `durationMs` includes those 0.5 s. A play that comes after that length
  closes the old output itself, so a late timer thread never refuses it. A player
  failure after the answer has no screen to go to: it goes to the log as a fixed
  code (`test phrase: output lost`, `not spoken`, `player stopped`), never with the
  sentence. A Start takes the test slot under the
  phase lock and closes the test output before its own session opens the headphones;
  a play still loading then answers `MEETING_RUNNING`. The output is always closed
  while the slot lock is held, so no Start or play finds the slot free while it is
  open. Lock order: phase, then the test slot.

## UI features (apps/ui/src/features)

Rows say what exists in the skeleton. Text marked "planned" is not built yet.

| Feature | Screen |
|---|---|
| shell and navigation | Sidebar Home, Live meeting, Meetings, Setup with badges (Live dot while running, Meetings count, Setup missing-count badge); back-to-Meetings chip; Settings sheet (five pages) from the Settings button and Cmd+comma. Planned; the wireframe is the spec (D-62) |
| command bar | Cmd+K palette: filter as you type, Enter runs the first item, Esc closes; go-to items, start and stop, settings, mute, partner voice, subtitle bar, compact window, appearance, language pair, one "Open <meeting title>" per saved meeting. Planned, M4 |
| home | Ready card, recent meetings. The mode switch lives on Live today. Planned (D-67): greeting, readiness, mode picker, Start meeting, Review setup, This Mac card, Recent meetings; E1 adds a Today section above Recent meetings |
| setup | Virtual microphone group, Models group, permissions, check and finish |
| live | Mode switch, mute and pause controls, status, captions with the voice state of each line, delay summary lines. Two direction lanes, partners and notes are planned |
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
`start_meeting` refuses with `SETUP_INCOMPLETE` or `START_CHECK_FAILED`. The
headphones check passes only when the default output is headphones and the box is
ticked; that device is the voice output of the session (ADR 0025).

## Build order

M0b shell first, then M1 (outgoing chain), M2 (incoming chain, speakers, mixer),
M3 (records, summary, history), M4 (settings, subtitle bar, signing), then E1 and
E2 in the same v1 release (D-43).
