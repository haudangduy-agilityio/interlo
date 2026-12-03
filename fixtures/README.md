# Fixtures

Fixtures are text only: no audio, no model files. A fixture made from a person's voice needs that person's written consent, recorded in this file. No fixture is made from a person's voice today, so the check accepts one consent value; add a new value to the check together with the first consent record.
`fixtures/ipc` holds the IPC contract payloads; the Rust and the UI test suites both read it.
`fixtures/audio` holds one sample of the output of the system audio tool (`system_profiler SPAudioDataType -json`) with generic device names; the `audio-io` tests read it.

`fixtures/speech/expected.tsv` holds one row per speech run: the run ID, the ID of its text in `docs/m0/reading-list.md`, the language, the accent group, the kind, the terms that a transcript must keep, and whether synthetic audio can be made for it. The expected transcript is the reading-list text of that ID. Group `vn` has no synthetic audio: no system voice speaks it. `node scripts/fixtures.mjs expected` prints the file.

Synthetic audio is not a fixture file and is not listed below. `node scripts/fixtures.mjs audio --out "$OUT_DIR"` writes it, with its own `index.tsv`, into a folder outside git.

## Files

Every file under `fixtures/` has one row, and `node scripts/fixtures.mjs check` compares the two numbers. File names are relative to `fixtures/`. Source is `synthetic` or `text`. Accent group is `none` or a list of `us`, `in` and `vn`.

| File | Source | Consent | Accent group |
|---|---|---|---|
| `README.md` | text | not needed: no recorded voice | none |
| `audio/system_profiler_audio.json` | text | not needed: no recorded voice | none |
| `ipc/README.md` | text | not needed: no recorded voice | none |
| `ipc/app_settings.json` | text | not needed: no recorded voice | none |
| `ipc/corrected_line.json` | text | not needed: no recorded voice | none |
| `ipc/args/add_note.json` | text | not needed: no recorded voice | none |
| `ipc/args/cancel_model_download.json` | text | not needed: no recorded voice | none |
| `ipc/args/correct_line.json` | text | not needed: no recorded voice | none |
| `ipc/args/download_model.json` | text | not needed: no recorded voice | none |
| `ipc/args/set_mute.json` | text | not needed: no recorded voice | none |
| `ipc/args/set_setting.json` | text | not needed: no recorded voice | none |
| `ipc/args/start_meeting.json` | text | not needed: no recorded voice | none |
| `ipc/args/revert_line_correction.json` | text | not needed: no recorded voice | none |
| `ipc/events/banner.json` | text | not needed: no recorded voice | none |
| `ipc/events/caption.json` | text | not needed: no recorded voice | none |
| `ipc/events/latency.json` | text | not needed: no recorded voice | none |
| `ipc/events/models_progress.json` | text | not needed: no recorded voice | none |
| `ipc/events/status.json` | text | not needed: no recorded voice | none |
| `ipc/events/voice.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_already_downloading.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_invalid_input.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_licence_not_accepted.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_meeting_running.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_model_error.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_no_headphones.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_no_meeting.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_not_implemented.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_setup_incomplete.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_start_check_failed.json` | text | not needed: no recorded voice | none |
| `ipc/ipc_error_start_failed.json` | text | not needed: no recorded voice | none |
| `ipc/meeting_summary_list.json` | text | not needed: no recorded voice | none |
| `ipc/model_info_list.json` | text | not needed: no recorded voice | none |
| `ipc/note.json` | text | not needed: no recorded voice | none |
| `ipc/note_list.json` | text | not needed: no recorded voice | none |
| `ipc/setup_status.json` | text | not needed: no recorded voice | none |
| `ipc/start_meeting_result.json` | text | not needed: no recorded voice | none |
| `ipc/test_phrase_result.json` | text | not needed: no recorded voice | none |
| `protocol/recorded/empty_result.json` | text | not needed: no recorded voice | none |
| `protocol/recorded/late_result.json` | text | not needed: no recorded voice | none |
| `protocol/recorded/repeated_event_id.json` | text | not needed: no recorded voice | none |
| `protocol/recorded/replaced_segment.json` | text | not needed: no recorded voice | none |
| `protocol/recorded/translation_first.json` | text | not needed: no recorded voice | none |
| `protocol/session_example.jsonl` | text | not needed: no recorded voice | none |
| `speech/expected.tsv` | text | not needed: no recorded voice | us, in, vn |
