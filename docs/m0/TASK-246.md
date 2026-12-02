# TASK-246: telemetry of the model runtime

D-76 requires that Interlo send nothing about its use to anyone. `shared_environment`
in the engine host crate builds the one runtime environment of the process, and since
2026-12-01 it builds it with the telemetry setting off. The test file
`crates/engine-host/tests/runtime_environment.rs` fails when the setting is removed or
changed, when product code names one of the listed ways to build the environment, and
when another crate manifest declares the runtime crate. It reads source text, because a
built environment cannot be asked for the setting.

## The library file that was read

Read on 2026-12-01 on the machine of `docs/m0/baseline.md`, macOS 26.4.1. The file is
the static library that the build of the runtime crate had already fetched; its SHA-256
equals the one in `docs/m0/M1-35.md`. The reading used the commands below, which neither
download nor run the file.

- SHA-256: `8a9d7b9ce57feaa0456df9b5c158c4c0ff948925edb58f523126a3bf27136641`
- Size: 83546072 bytes.
- Version: `1.31.0`, the version that the download list of the runtime crate names.
  Command 1 prints one more version-like string.

## Verified by reading the file

- In the telemetry class, the functions that enable and disable telemetry events return
  at once, and the query "is telemetry enabled" returns zero.
- The symbol list has one class with the enable and disable functions, next to the two
  entry points of the programming interface. The entry points were not read.
- The list of symbols that the file needs from outside has no match for the second part
  of command 4: no socket, connect, send, name resolution, HTTP or TLS function of those
  patterns, and no URL session, connection or request class.
- The same list does name the general address class of the operating system, which holds
  file and web addresses, calls that build an address, open or compile a model at an
  address, move a file item and load content from an address (third part of command 4),
  and the lookup functions `dlopen` and `dlsym`.
- The text strings hold eight web addresses that start with `http` or `https`: research
  papers, reference documentation, an encyclopedia page, a code hosting page and one
  shortened link inside the help text of an operator. The target of the shortened link was
  not opened. Addresses without that start were not searched.

## Inference, not verified

- The macOS platform object returns one of its own members as the telemetry provider
  (command 3). Because no other class has the enable and disable functions, that member
  is taken to be the empty class. In this file the setting would then change nothing; it
  is meant to protect against a later library file that does send.
- The calls that take an address work on model files of this Mac.
- None of the eight web addresses is a place that collects data.

## Not verified

- Network traffic of the app or of a model run. Nobody watched it, and this note makes no
  statement about data that did or did not leave the Mac.
- The linked application binary.
- The operating system frameworks that the file calls.
- What code looks up or calls by name while it runs: the file needs `dlopen`, `dlsym`
  and the message calls of the operating system, so the static symbol list cannot rule
  out such a call.
- Library files for other platforms, and the way the publisher built this file.
- Any other library file. After a change of the runtime crate version, repeat the
  commands below and replace this record.

## Limits of the test

- It knows the listed ways to build the environment: the two builder functions, the
  builder type and the test helper of the runtime crate. In a `use` it also reports an
  import of one of these names, a new name for the runtime crate or its `environment`
  module, the crate named by itself (`use ::ort;`), and any `pub` use of the runtime
  crate. It does not resolve a path: `use crate::ort::init;` is not reported by itself. A
  builder that a macro or another crate creates without one of these names is not
  caught.
- The runtime crate also publishes its low-level interface. Code that creates an
  environment through it uses none of the listed names. That interface needs `unsafe`
  code, which the workspace lints deny by default.
- It reads each crate manifest line by line. A dependency written over several lines in a
  form that one line does not show is not caught.
- It does not read `bench/`. The spike of `docs/m0/M1-35.md` builds an environment with
  default settings; it is a separate workspace and never part of the product.

## Commands to repeat the reading

Find the file, then set `RUNTIME_LIB` to the path that the first command prints. Choose
the path whose SHA-256 you want to record if it prints more than one.

```bash
find "$HOME/Library/Caches" -type f -name '*.a' -size +50M 2>/dev/null
```

1. Identity and version.

```bash
sw_vers -productVersion
shasum -a 256 "$RUNTIME_LIB"
stat -f %z "$RUNTIME_LIB"
strings -a "$RUNTIME_LIB" | grep -xE '[0-9]+\.[0-9]+\.[0-9]+' | sort | uniq -c
```

2. Telemetry functions. Expected: the query sets register `w0` to zero and returns;
   enable and disable are a single `ret`; four symbols in the second list.

```bash
otool -tvV "$RUNTIME_LIB" | grep -A2 -E '^__ZNK[0-9A-Za-z_]*9Telemetry[0-9]+(IsEnabled|EnableTelemetryEvents|DisableTelemetryEvents)Ev:'
nm "$RUNTIME_LIB" | grep -oE '_ZNK?[0-9A-Za-z_]*(Enable|Disable)TelemetryEventsE[0-9A-Za-z_]*' | sort -u
```

3. The provider of the macOS platform object.

```bash
otool -tvV "$RUNTIME_LIB" | grep -A2 -E '^__ZNK[0-9A-Za-z_]*PosixEnv20GetTelemetryProviderEv:'
```

4. Outside symbols. The first command is the control: it must print symbols, or the
   other two prove nothing. Expected for the second command: no line. The third command
   lists the calls that take an address.

```bash
nm -u "$RUNTIME_LIB" | grep -xE '_(open|read|malloc|dlopen|dlsym)' | sort | uniq -c
nm -u "$RUNTIME_LIB" | grep -E '^_(socket|connect|send|sendto|sendmsg|getaddrinfo|gethostbyname|res_query|SSL_.*|nw_.*|CFHTTP.*|CFSocket.*|CFStream.*)$|_(easy|multi)_(init|perform)|^_OBJC_CLASS_\$_NS(URLSession|URLConnection|URLRequest|MutableURLRequest)' | sort | uniq -c
nm -u "$RUNTIME_LIB" | grep -E 'URL' | sort | uniq -c
```

5. Web addresses in the text strings.

```bash
strings -a "$RUNTIME_LIB" | grep -oE 'https?://[^[:space:]"<>)]+' | sort | uniq -c
```
