# IPC contract

The Rust shell (`apps/desktop/src-tauri/src/ipc.rs`, `src/commands/`,
`src/events.rs`) and the UI (`apps/ui/src/ipc/types.ts`) implement this file.
Change all three in one change.

Rules: commands are snake_case; JSON fields are camelCase; every command returns
a value or rejects with `IpcError`. The UI calls commands through
`invoke` and `listen` of the `@tauri-apps/api` package (the global `window.__TAURI__` is off);
tests and the browser use the mock transport.

Sample payloads for every result, error, event and command argument are in
`fixtures/ipc/` (`args/` holds the arguments). The Rust and UI contract tests read them.

Webview rules: each command is granted to the main window by name
(`apps/desktop/src-tauri/capabilities/default.json`; the list is in `build.rs`).
A new command needs an entry in both files. The webview can show only the app's
own origin; any other navigation is denied.

The main window starts hidden (`"visible": false` in `tauri.conf.json`). The page shows it
after it has mounted (`apps/ui/src/ipc/showWindow.ts`), so the owner never sees the empty
native window colour. The capability grants `core:window:allow-show` for this and no other
window permission. If the page does not show the window, the shell does after 3 seconds
(`src/first_paint.rs`).

## Errors

```ts
type IpcError = {
  code:
    | "SETUP_INCOMPLETE" | "START_CHECK_FAILED" | "NOT_IMPLEMENTED"
    | "MEETING_RUNNING" | "NO_MEETING" | "INVALID_INPUT" | "MODEL_ERROR" | "START_FAILED";
  message: string;
  details?: string[]; // only for START_CHECK_FAILED; absent from the JSON otherwise
};
```

`details` for START_CHECK_FAILED holds the ids of the failed per-meeting checks of
`start_meeting`, or `["headphones"]` for a `play_test_phrase` that found no headphones or
could not open them,
in the fixed order `"headphones"`, `"meetingMic"`, `"meetingApp"`, `"routing"`
(never empty, no duplicates). Every other code omits the field.

## Commands

| Command | Arguments | Returns | Errors |
|---|---|---|---|
| check_setup | none | `SetupStatus` | none |
| list_models | none | `ModelInfo[]` | NOT_IMPLEMENTED (default build; the demo-data feature returns sample models). A pack with a running download shows `downloading` |
| download_model | `{ id, licenceAccepted: boolean }` | nothing | INVALID_INPUT (unknown id; licence not accepted; `Already downloading.`), MEETING_RUNNING (`A meeting is running.`), MODEL_ERROR (`Download failed: <cause>.` for a D-1 cause); a cancel returns Ok |
| cancel_model_download | `{ id }` | nothing | INVALID_INPUT (unknown id) |
| start_meeting | `{ mode: "off" \| "listen" \| "speak" \| "both", meetingAppId: string, checks: { headphonesConfirmed: boolean, meetingMicConfirmed: boolean } }` | `{ meetingId }` | INVALID_INPUT (unknown mode), NOT_IMPLEMENTED (modes `off` and `listen`: `This mode is not available yet.`), MEETING_RUNNING, SETUP_INCOMPLETE, START_CHECK_FAILED (a meeting app id that is empty, longer than 64 characters or holds a control character fails the "meeting app chosen" check), START_FAILED, NO_MEETING (a stop came before the session ran, or a new load of the main page replaced the page that asked) |
| stop_meeting | none | `{ meetingId }` | NO_MEETING (no session). Ok also while a start is still pending |
| play_test_phrase | none | `{ durationMs }`: how long the play holds the headphones, the phrase and 0.5 s after it; the next play is accepted after it | MEETING_RUNNING (`A meeting is running.`; also when a Start takes the test while the voice loads), INVALID_INPUT (`The test phrase is already playing.`), MODEL_ERROR (`A model file failed its check.` for the voice pack; `The English voice could not be loaded.` when the voice cannot load or speak, or the policy refuses it), START_CHECK_FAILED with `details: ["headphones"]` (`No headphones detected. Connect headphones, then press Re-check.` when the default output is not headphones or the device list cannot be read; `The headphone output could not be opened.`). The first that applies, in this order. A `demo-data` build has no voice and answers MODEL_ERROR (`The English voice could not be loaded.`) |
| set_mute | `{ direction: "out" \| "in", muted }` | nothing | NO_MEETING (no meeting runs, or one is still starting), NOT_IMPLEMENTED (a meeting runs: `Muting is not available yet.`; muting is not built, so it never answers Ok) |
| list_meetings | none | `MeetingSummary[]`, newest first | NOT_IMPLEMENTED (default build) |
| get_settings | none | `AppSettings` | NOT_IMPLEMENTED (default build) |
| set_setting | `{ key, value }` | nothing | INVALID_INPUT, NOT_IMPLEMENTED (input is valid, nothing is stored yet) |
| list_notes | none | `Note[]`, newest first | NOT_IMPLEMENTED (default build) |
| add_note | `{ text, tag }` | `Note` | INVALID_INPUT, NOT_IMPLEMENTED (input is valid, nothing is stored yet) |
| correct_line | `{ meetingId, lineId, text }` | `{ lineId, text, createdAtMs }` | INVALID_INPUT, MEETING_RUNNING (`A meeting is running.`), NOT_IMPLEMENTED (input is valid and no meeting runs; no store is open in the app yet) |
| revert_line_correction | `{ meetingId, lineId }` | nothing | INVALID_INPUT, MEETING_RUNNING (`A meeting is running.`), NOT_IMPLEMENTED (as for `correct_line`) |

Behaviour rules:

- `check_setup`: a default build returns the real status of this Mac, never an error
  (M1-41). The shell runs the readiness probe of `audio-io` on a blocking thread and
  maps its eight rows one to one; the typed `fix` and the Bluetooth `warning` of the
  report are not part of the payload yet (M1-13, M1-48). The microphone row comes from
  opening the microphone for a moment: the first call after the app starts may show
  the system permission dialog; while it is open the row can read `error`, and the
  next call shows the answer. A permission seen as granted is kept for the app
  session; any other result is probed again at the next call. Calls that overlap share
  one run: the first runs the check and the others get the same answer, which can be
  older than the moment they called. While a session is `starting` or `running` the
  microphone is not opened: the `mic` row is `ok` if this app run already saw the
  permission granted, else `error` with the detail `Microphone check waits until the
  meeting ends`; the other rows are read as usual. The check that a start makes for
  itself, once its session is `starting`, still opens the microphone once. The capture row is the
  2-channel virtual device until the process tap exists (#73). In a default build
  the four model rows are `missing` until the model manager reports (M1-04), so
  `canStart` is false. The developer build (feature `dev-models`) reads the folder
  that `INTERLO_DEV_MODELS_DIR` names: it checks every file of every pack once from
  app launch, `check_setup` waits for that check, and each model row is `ok`,
  `missing` (a file is not there: `<model name> not downloaded`) or `error`
  (`A model file failed its check`). Without a usable folder the four rows are
  `missing` with `INTERLO_DEV_MODELS_DIR does not name a model folder`. If
  the devices cannot be read, `mic`, `capture`, `vmic` and `phones` are `error` rows
  with the detail `Devices cannot be read`. The `demo-data` feature returns a fixed
  sample instead.
- `download_model`: `id` is a `ModelInfo.id`, which equals the `SetupItemId` of
  the model: `"sr"`, `"tr"`, `"enV"` or `"viV"`, spelled exactly. Both fields are
  required and no other key is accepted. Refusals run in this order: an unknown id
  (also `"mic"`, `"SR"`, `""`, or a URL) returns INVALID_INPUT with `Unknown model: <id>.`;
  `licenceAccepted: false` returns INVALID_INPUT with the message
  `Accept the licence first.`; a session that exists (starting, running or stopping)
  returns MEETING_RUNNING with `A meeting is running.`; a download of the same pack that is still running
  returns INVALID_INPUT with `Already downloading.` (`enV` and `viV` share one
  pack). The licence flag is read on every call and never stored. Only then does
  the shell show a native dialog that names the model, its source host and its
  size. A declined or closed dialog returns Ok and changes nothing; the webview
  flag alone never starts a download. If a session was accepted while the dialog was
  open, a confirmed download returns MEETING_RUNNING and no transfer starts. A
  confirmed download starts the table-pinned transfer through the policy-owned
  client. A D-1 failure returns MODEL_ERROR with exactly `Download failed: <cause>.`;
  a meeting stop returns MEETING_RUNNING with `A meeting is running.`, and a cancel
  returns Ok. The call returns when the download has ended or was cancelled, and
  while it runs `list_models` shows the models of the pack as `downloading`. The shell resolves the id against its
  compiled-in model table and never accepts a URL from the webview (D-52). The UI
  sends `licenceAccepted: true` only after the owner ticked the licence box for
  that model. The main window holds no `dialog:` permission: only Rust shows the
  dialog.
- `cancel_model_download`: `id` rules as for `download_model`. An unknown id returns
  INVALID_INPUT with `Unknown model: <id>.`. A known id returns Ok: if a download
  of its pack runs, the transfer stops, the partial file is removed and the waiting
  `download_model` returns Ok; if none runs, nothing changes. During a request the
  command returns promptly and discards any later worker result; during a body read
  the stop is observed before the next block, when the current read returns (a silent
  server ends it at the 30 s read limit).
- `start_meeting`: `mode` is sent as a string. The shell parses it, so an
  unknown value (also `"Both"`, `""`) returns INVALID_INPUT with a message, never a
  transport error. Refusals run in this order: INVALID_INPUT (mode),
  NOT_IMPLEMENTED (modes `off` and `listen`), NO_MEETING (`No meeting is running.`,
  default build: the request counts as asking from a page that a new load of the main
  page replaced, see the event rules), MEETING_RUNNING (`A meeting is already
  running.`: a session exists, also one that is starting), SETUP_INCOMPLETE,
  START_CHECK_FAILED. The first one that applies is returned; nothing starts and no
  event is sent. `meetingAppId` and both `checks` fields are required; an unknown key
  inside `checks` is rejected.
- A start that passed every refusal sends `starting`, checks the files of the packs
  `asr`, `translation` and `voice`, loads the speech engines, waits for a microphone
  probe that an earlier check abandoned and that still runs (at most 2 seconds),
  opens the microphone, then the headphone output, and sends `running`; the call
  then returns.
  A failure after `starting` sends `idle` and returns START_FAILED with one of
  `A model file failed its check.`, `The speech models could not be loaded.`,
  `The microphone could not be opened.` (also when the probe is still running after
  the 2 seconds), `The headphone output could not be opened.`
  or, when the start itself stopped working,
  `Speech processing stopped. Press Start to try again.` A `stop_meeting` while the
  start is pending, also while it waits for that probe, answers Ok at once and sends
  `idle`; the pending `start_meeting` answers NO_MEETING and sends nothing more.
- The headphone output is the device that the `headphones` check accepted, opened by
  its name (ADR 0025). It cannot be opened when, up to and including the opening,
  that device is gone, cannot be opened, or two output devices share its name; the
  microphone is then closed. A start that fails or is stopped after the output opened
  closes it. `stop_meeting` closes the output of a running session before it returns.
- The `demo-data` feature keeps the sample meeting flow in place of this session.
- Per-meeting checks (START_CHECK_FAILED), decided by the owner at every Start. A check
  fails when:
  - `headphones`: the default output device is not headphones, or
    `checks.headphonesConfirmed` is false. By the connection the system reports,
    headphones are a built-in output that the system names as headphones and every
    output connected by Bluetooth or USB, whatever it plays through. Built-in
    speakers, HDMI, DisplayPort, a virtual device, a combined device, any other
    connection and no default output are not headphones (ADR 0025);
  - `meetingMic`: `checks.meetingMicConfirmed` is false (the meeting app's microphone
    must be the Interlo virtual microphone);
  - `meetingApp`: `meetingAppId` is blank after trimming;
  - `routing`: the capture route and the English-voice output would share one virtual
    device (a fact from the shell, never an argument).

  The message is `Confirm before starting: <list>.` where `<list>` joins, in the same
  fixed order and with ", ", the texts of the failed checks: `headphones in use`,
  `meeting app microphone set to Interlo`, `meeting app chosen`,
  `capture and voice output on separate devices`. `details` holds the failed ids.
  This message rule is for `start_meeting`; `play_test_phrase` uses the messages of its
  own row.
  The UI shows `headphones` and `meetingMic` with a confirm control and the other two as
  fix steps.
- `set_mute`: returns NO_MEETING when no meeting runs. The mute state is not stored yet.
  `direction` is typed: a value other than `"out"` or `"in"` is rejected by the
  bridge as a plain string error, not an `IpcError`. The UI never sends one.
- `set_setting`: INVALID_INPUT for an unknown key or a wrong value shape.
  `autoDeleteDays` must be `null` or an integer from 1 to 4294967295; `0`, a
  negative number, a fraction and a string are INVALID_INPUT.
- `list_meetings` is ordered by `startedAtMs`, newest first. `list_notes` is
  ordered by `createdAtMs`, newest first.
- `add_note` refuses with INVALID_INPUT when: `text` is blank after trimming; `text`
  is longer than 5000 characters after trimming (characters, not bytes); `tag`
  contains whitespace between non-space characters (for example `"two words"`);
  `tag` is longer than 64 characters after normalizing. Tag rule (the same as
  `normalize_tag` in `crates/workspace-notes`): trim, drop leading `#`, lowercase. A
  missing, blank or `#`-only tag means no tag (`tag: null`). The returned `Note`
  holds the trimmed text and the normalized tag.
- Ids (`meetingId`, `Note.id`) are unique, also when two are made in the same
  millisecond. Treat them as opaque strings.
- Caption corrections (`correct_line`, `revert_line_correction`): a saved final line is
  never rewritten. A correction is a separate record beside the line, kept on this Mac
  only; every correction is kept, and a revert goes back to the original text. Only the
  text the speaker said can be fixed, not the translation or the voice. The commands
  refuse in this order: INVALID_INPUT (a `meetingId`, `lineId` or `text` that is not
  text; `text` empty after trimming, with a control character, or longer than 2000
  characters after trimming, counted in characters and not bytes), then MEETING_RUNNING
  (a meeting is starting or running), then NOT_IMPLEMENTED. The result holds the trimmed
  text. No message carries the correction text. An unknown line, a line of another
  meeting, a line that is not final and a revert with nothing to revert are refused by
  the store before anything is written.
- Export rule, one sentence: An export uses the effective text of a line and does not carry the original text.
  The effective text is the newest correction of the line, else the saved text. No export
  exists yet; the export must follow this rule when it is built.

SETUP_INCOMPLETE message: `Finish setup first. Not turned on yet: <groups>.`
where `<groups>` is `SetupStatus.missingGroups` joined with ", " (never empty when
the error is returned), for example `Finish setup first. Not turned on yet: Microphone, Models.`

## Types

```ts
type SetupItem = {
  id: "mic" | "capture" | "vmic" | "phones" | "sr" | "tr" | "enV" | "viV";
  group: "devices" | "virtualMicrophone" | "models";
  state: "ok" | "missing" | "installing" | "error";
  detail: string;
};
type SetupStatus = { items: SetupItem[]; canStart: boolean; missingGroups: string[] };
// One rule for every mode: canStart needs mic, capture, vmic, sr, tr, enV and viV
// all in state "ok". "phones" never blocks; it is a per-meeting check.
// Item groups by id: devices = mic, phones, capture;
// virtualMicrophone = vmic; models = sr, tr, enV, viV.
// missingGroups holds display names, in this order, only for required items that
// are not "ok" or are absent from `items`: "Microphone" (mic), "Meeting audio"
// (capture), "Virtual microphone" (vmic), "Models" (any of sr, tr, enV, viV).
// An empty `items` list gives all four names. canStart is true exactly when
// missingGroups is empty.

type StartMeetingArgs = {
  mode: "off" | "listen" | "speak" | "both";
  meetingAppId: string; // identifier of the chosen meeting app; blank fails "meetingApp"
  checks: { headphonesConfirmed: boolean; meetingMicConfirmed: boolean };
};

// ModelInfo.id is the SetupItemId of the model: "sr" | "tr" | "enV" | "viV".
// licence is a short line for the download dialog; nonCommercial is true when the
// licence forbids commercial use. Both are required.
type ModelInfo = {
  id: string; name: string; sizeBytes: number;
  state: "ok" | "missing" | "downloading" | "error";
  licence: string; nonCommercial: boolean;
};
type DownloadModelArgs = { id: string; licenceAccepted: boolean };
type CancelModelDownloadArgs = { id: string };
type ModelsProgressEvent = {
  id: string; receivedBytes: number; totalBytes: number;
  state: "downloading" | "verifying" | "ok" | "error";
};
type MeetingSummary = {
  id: string; title: string; startedAtMs: number; durationSec: number;
  status: "ready" | "generating" | "interrupted" | "failed";
};
type AppSettings = { uiLanguage: "en" | "vi"; ducking: boolean; autoDeleteDays: number | null };
type Note = { id: string; text: string; tag: string | null; createdAtMs: number };
```

## Events

| Event | Payload |
|---|---|
| `meeting://caption` | `{ lineId, direction: "out" \| "in", isFinal, source, target, targetStatus, targetDelayMs, delayMs }` |
| `meeting://voice` | `{ lineId, status: "pending" \| "started" \| "notSpoken", delayMs }` |
| `meeting://latency` | `{ p50Ms, p95Ms, target: null \| { p50Ms, p95Ms }, voice: null \| { p50Ms, p95Ms } }` |
| `meeting://status` | `{ state: "idle" \| "starting" \| "running" \| "stopping" }` |
| `meeting://banner` | `{ kind: "info" \| "warning" \| "error", message }` |
| `models://progress` | `{ id, receivedBytes, totalBytes, state: "downloading" \| "verifying" \| "ok" \| "error" }` |

Event rules:

- When the main page starts loading, including on a reload, the shell stops an active
  session. An idle session is unchanged and emits no error or status event. The
  headphone output of a stopped session is closed before the shell has finished
  handling the page load. In a default build, a `start_meeting` that arrived before
  that load and has not taken the session is refused when it runs, and it sends
  nothing: NO_MEETING, unless a mode refusal comes first. From the first start
  request that waits for its command to read the page until none waits, every
  request counts as asking from the page of that first one. So after a stalled old
  start, a start of the new page can be refused with NO_MEETING.
- `meeting://status`: `starting` when a start has passed its refusals, `running` when
  the session runs, `idle` after a stop, after a start that failed once `starting` was
  sent, and when a running session ends by itself. A refused command sends nothing.
  `stopping` is not sent yet. When a session ends by itself, its headphone output is
  closed before `idle` is sent.
- No caption, voice, latency or banner event of a session follows its stop.
- `meeting://caption` is batched: the shell sends caption events in one batch per 50 ms
  window (`CAPTION_WINDOW_MS`, at most 20 batches a second). The window opens at the
  first caption of a batch and ends 50 ms later; an event 49 ms after the first joins the
  batch and an event 50 ms after it starts the next one. A batch holds one event per
  `lineId`, its most advanced state: a final line takes its translation in the same batch
  and is never rewritten. Queued captions go out before any voice, latency or banner
  event and before `idle`; no caption follows a stop. Such an event ends the open window
  early, so the rate limit holds between those events only. The chain sends a latency
  event right after each line today, so each line leaves at once. Each caption event
  comes from the caption that the transcript coordinator holds for the line, after the
  fact is written to the journal, so a replay of the journal gives the same lines. A
  journal that cannot be written sends one banner, `Transcript is not being saved.` (kind
  `warning`), once per session, and the captions go on. The UI must still accept several
  events for one `lineId` and must not rely on their timing. The speech chain sends one
  caption per recognized piece of
  speech: `isFinal` true, `direction` `out`, the Vietnamese text in `source`, an empty
  `target`, `targetStatus` `pending`, `targetDelayMs` null, a `lineId` not used before
  in this app run and `delayMs`, a whole number, 0 or more: the milliseconds from the
  end-of-speech report (about 256 ms after speech ends), or the forced cut at 15 s, until
  its text is ready.
- A second `meeting://caption` for the line follows when its translation ends, in the
  order of the sentences, with the same `lineId`, `direction`, `source` and `delayMs`.
  `targetStatus` is `done` (English text in `target`; `targetDelayMs` counts from the
  same moment as `delayMs` until the English text is ready), `failed` (both translation
  attempts failed, or translation stopped) or `none` (the translator returned no text).
  For `failed` and `none`, `target` is empty and `targetDelayMs` is null.
  `targetStatus` has no other value. A session that ends first sends no second event,
  so the UI ends the wait itself.
- `meeting://voice` reports the English voice of one caption line; `lineId` is the one
  of its caption events. Each line with `targetStatus` `done` gets `pending`, after
  that caption event. A line with `failed` or `none` gets no voice event.
  - `started`: the headphone output took the first sample of the sentence. `delayMs`
    is a whole number, 0 or more: the milliseconds from the end-of-speech report, or
    the forced cut at 15 s, until that moment, so it includes the wait behind earlier
    sentences and not the delay of the device itself. It differs from that value by
    20 ms at most.
  - `notSpoken`: the line will not be spoken (for example both voice calls gave no
    sound, the voice engine stopped, the full playback queue refused the sentence, the
    output was lost, or the player stopped working), or a lost output or a stopped
    player cut it while it played.
  - `delayMs` is JSON `null` for `pending` and `notSpoken`; the key is always present.
  - The order for one line is `pending`, `started`, `notSpoken`; a line can go from
    `pending` straight to `notSpoken`, and a line that played to its end gets nothing
    after `started`. The UI never replaces a later state with an earlier or repeated
    one, and ignores an event for a line it does not have.
  - A session that ends sends no event for its pending lines. At `idle` the UI turns
    `pending` into `notSpoken`; a `started` line keeps its delay.
- `meeting://latency` follows each source caption, each `done` caption and each first
  sound of a voice. `p50Ms` and `p95Ms` are the nearest-rank percentiles of the source
  delays of this session. `target` holds the same two values for the translation
  delays, or null before the first `done` line. `voice` holds them for the voice
  delays, those of sentences that were cut later included, or null until a voice of
  this session is heard.
- `meeting://banner` from a session: `warning` `One sentence could not be
  recognized.` (the session goes on); `error` `Microphone disconnected. Your outgoing
  direction is stopped. Reconnect it, then press Start.` or `Speech processing
  stopped. Press Start to try again.` (the session has ended). `warning` `Translation
  stopped. Captions keep running in Vietnamese.` is sent once when the translator stops
  working (the session goes on). `warning` `English voice stopped. Captions and
  translation keep running.` is sent once when the voice engine stops working: the
  session goes on, sentences with made audio still play, and the next Start loads the
  engines again. The same `English voice stopped` warning is sent when the player that
  writes to the headphones stops working: the shell closes the output, the waiting and
  playing lines and the later ones get `notSpoken`, no further voice call is made and the
  next Start speaks again. A session sends this warning at most once. `warning`
  `Headphones disconnected. The English voice stopped.
  Reconnect them, press Stop, then Start.` is sent once when the headphone output is
  lost (unplugged or disconnected, its sample rate changed, or no sample taken for
  5 s while the app has audio for it): the session goes on and no sound goes to
  another device. A loss between the opening of the output and `running` is reported
  once the session runs. A sentence that is not spoken for another reason raises no
  banner.
- `models://progress` reports one model download: `id` is a `ModelInfo.id`, the byte
  counts are integers, `state` is one of the four names above. Downloads are not
  wired yet, so the shell sends no such event; the UI must still handle it and
  ignore an id it does not know.
