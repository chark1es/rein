# Telemetry export

Send a computer's traces, metrics and logs to an OpenTelemetry collector you run or pay for.

Export is off until you name an address. rein has no address of its own, and nothing goes to rein's
developer. It is set per computer, in a file; there is no Settings page for it.

## Turn it on

1. Create `telemetry.json` in the daemon's data folder: `~/.local/share/rein` on Linux,
   `~/Library/Application Support/rein` on macOS, `%APPDATA%\rein` on Windows, or the folder given
   with `--data-dir` or `REIN_DATA_DIR`.
2. Name your collector:

   ```json
   {
     "endpoint": "https://collector.example.com:4318",
     "headers": { "authorization": "Bearer YOUR_KEY" }
   }
   ```

3. Restart the daemon. The file is read once, at start.

The daemon's log then says `exporting telemetry` and which signals it sends. To turn export off,
delete the file and restart.

## Settings

| Setting | What it does |
| --- | --- |
| `endpoint` | Base address. rein adds `/v1/traces`, `/v1/metrics` and `/v1/logs`. |
| `traces_endpoint`, `metrics_endpoint`, `logs_endpoint` | The full address for one signal, used as written. It wins over `endpoint`. |
| `headers` | Headers sent with every request, to every address in the file. |

To export only some signals, leave out `endpoint` and name those addresses.

- The collector must accept **OTLP over HTTP with JSON**, usually on port 4318. gRPC (port 4317) is
  not supported.
- With `headers` set, an address must use `https://` unless it is this computer, so a key never
  crosses a network unencrypted. Without headers, `http://` works anywhere.
- `headers` cannot set the ones that carry the request itself: `content-type`, `content-length`,
  `content-encoding`, `host`, `transfer-encoding`, `connection`, `keep-alive`, `proxy-connection`,
  `te`, `trailer`, `upgrade` and `expect`. Naming one leaves export off.
- An address cannot hold a user name or password. Redirects are not followed.
- An unknown setting or a mistake leaves export off. The daemon still starts, and its log says what
  is wrong without quoting the file.
- The `OTEL_*` environment variables are not read. Every agent and terminal inherits the daemon's
  environment, which is no place for a key. The usual proxy variables (`HTTPS_PROXY`) do apply.

The data folder is private to your account, but agents run as you and can read the file. Use a key
that can only send telemetry.

## What is sent

Every text rein sends is a word built into the daemon. Prompts, replies, file paths, project and
thread names, ids, models, error messages and keys are never included.

**Traces**

| Span | Attributes |
| --- | --- |
| One per client request, named after its kind, such as `get_thread` | `rein.outcome` |
| `agent.turn`, one per finished turn | `rein.harness`, `rein.outcome` |
| `daemon.start` | none |

Each span is a trace of its own. A request's outcome is `ok`, an error class such as `not_found`,
`error` when the class is not known, or `deferred`. `deferred` means another task answers or the
reply is streamed; the span then covers only the time until the request was handed over. A request
turned away early, such as one the device has no permission for, has its error's class too. One that
could not be read at all is named `invalid`.

**Metrics**, every 60 seconds, as totals since the daemon started

| Metric | Type | Attributes |
| --- | --- | --- |
| `rein.request.duration` | histogram, seconds | `rein.request.method`, `rein.outcome` |
| `rein.agent.turn.duration` | histogram, seconds | `rein.harness`, `rein.outcome` |
| `rein.connections` | gauge | none |
| `process.uptime` | gauge, seconds | none |
| `rein.telemetry.dropped` | counter | `rein.signal` |

**Logs**

- `daemon started`, `daemon stopped`, `agent turn finished` and `request failed`. All but
  `daemon stopped` carry the ids of their span.
- rein's own log lines at `info` and above, as severity, module and source line number. **The message
  and its values are left out**, because they can hold paths and errors. Read the full line in the
  computer's own log.

Everything also carries `service.name` (`reind`), `service.version`, `os.type` and a
`service.instance.id` that is new on every start. The computer's name is not sent. Your collector
still sees the address the requests come from.

## Limits

- Recording never waits. Up to 2,048 spans and 2,048 log records are queued in memory. Past that, new
  ones are dropped and counted in `rein.telemetry.dropped`.
- Records are sent in batches of up to 256, at most 5 seconds after the first.
- A batch is tried three times when the collector is busy or cannot be reached, then dropped. Nothing
  is kept on disk. An outage is logged once, and once more when it ends.
- When the daemon stops, it spends at most 0.75 seconds sending what is left. Nothing is
  tried again by then: a batch waiting for another try is dropped, and so is anything still being
  sent when the time is over.

The code is in `crates/rein-daemon/src/telemetry/`.
