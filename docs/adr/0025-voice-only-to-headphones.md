# 0025. The English voice plays only on headphones, on the device checked at Start

- Status: accepted
- Date: 2026-12-01
- Decision ID: none (decisions 4 and 5 of the SL-03 SPEC, made by the owner on 2026-12-01)

## Context

The app speaks the English of each translated sentence to the owner. Sound from a
loudspeaker can reach the microphone again. The older rule (FR-72) refuses only
the built-in speakers while the headphones box is not ticked, so every other
output passes without the box. The system reports how an output is connected, not
what it plays through. The audio library also has a handle that follows the output
the system selects: after an unplug it would move the voice to the speakers.

## Decision

The voice goes only to the default output of the Mac at Start, and only when that
output is of the kind headphones and the owner ticked `I use headphones` at this
Start. The app opens the device by its exact name from the device list, never
asks the audio library for the default output, and never moves the voice to
another device.

| Output, by the connection the system reports | Kind headphones |
|---|---|
| Built-in output that the system names as headphones | Yes |
| Any output connected by Bluetooth or USB, whatever it plays through | Yes |
| Built-in speakers, HDMI, DisplayPort, a virtual device, a combined device, any other connection, no default output | No |

- A failed check refuses Start with `START_CHECK_FAILED` and the id
  `headphones`.
- Start is refused with `The headphone output could not be opened.` when the
  checked device is gone, cannot be opened, or shares its name with another
  output.
- The output is lost when the device is unplugged or disconnected, when its
  sample rate changes, or when it takes no sample for 5 s while the app has audio
  for it. The voice then stops, captions and translation continue, and nothing
  reconnects. The next Start chooses the device again.
- A change of the default output while the headphone output works changes
  nothing.

## Consequences

- For this output, the rule replaces "built-in speakers are refused unless
  headphones are confirmed" (FR-72). The `headphones` check of ADR 0009 now also
  needs an output of the kind headphones: the tick alone does not pass.
- Known limit: the system does not tell a Bluetooth or USB speaker apart from
  headphones, the speaker of a USB display included. The tick is the only guard
  for them.
- Known limit: the device is identified by its exact name. If another output takes
  that name between the check and the open, the app opens that output.
- With a headset on the built-in jack, an unplug can remove the microphone too.
  The session then ends with the microphone banner.
- A Bluetooth headset can change its rate after its microphone opens. That counts
  as a lost output.
- A lost output holds and replays nothing. Hold and replay (FR-67, D-118) and the
  button "Retry output" stay with issue 89.
- The sound to the meeting and the incoming direction are not covered.
- `check_listening_device` in `audio-io` keeps the older rule. The app does not
  call it.
- In force through the `headphones` start check of the shell,
  `default_headphones` and `HeadphoneOutput` in `audio-io`, the tests in
  `crates/audio-io/tests/headphone_output.rs` (one scans the source for a request
  of the default output), and the lost-output tests in
  `crates/playback/tests/player.rs`.
