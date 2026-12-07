# In-process Workbench feasibility spike

Feasible, with a narrow adapter; do not rewrite organise yet. This branch changes
no Rust behavior. Nothing has been merged or committed to main.

## Evidence (2026-11-30)

Inspected the local `/Users/devnull/Projects/sasi/islandora_workbench` checkout.
Ran its actual `create()` in this Python process, using a one-record copy of
`g/data/examples/deep-nesting/ingest-2099_04-dev/components.config.yml` and its
first CSV row, with a unique identifier and title. POST returned 201 and the
adapter emitted `node_created` with nid **1579**:
https://isle.dvnl.work/node/1579 (DEV).

Record: `python_spike_471e9f3c19f6`. This node remains on DEV for inspection.
The live test was nodes-only; no media were uploaded. Rollback config, CSV, log,
input and SQLite map are isolated in `/private/tmp/organise-python-spike/`.
The successful rollback CSV is `rollback.2026_11_30_11_08_06.csv`.
Credentials were read from the existing `g/credentials-isle.yml`, never copied.
An earlier sandboxed attempt failed DNS and was stopped while retrying.

Four unittest checks pass: exact DEV host validation, blocking writes before
transport, refusing redirects, and loading task definitions without argparse.
A Textual `run_test()` check with a synthetic worker event verified rendering and
thread-to-screen delivery. The real create ran headlessly, not inside a physical
terminal. Media, live adaptive pauses, retries, hierarchy and Windows execution
remain unvalidated.

## Run

Install uv and use the Workbench source checkout directly (not an assumed pip
library interface):

```sh
uv sync --project python
uv run --project python python python/spike.py \
  --workbench /path/to/islandora_workbench \
  --config /absolute/path/to/ingest-example-dev/components.config.yml
```

Append `--headless` for events on stdout alongside legacy Workbench output.
This command **creates records**. Use a fresh, reviewed DEV bundle: replaying an
existing bundle can create duplicates. Credentials must be referenced through
`credentials_file_path` pointing to `g/credentials-*.yml`. This clone has no g/
folder; the live check used the original checkout's credential path.

`uv run --project python python -m unittest discover -s python -v` runs checks.
The dependency lock is included. Workbench itself is external and unpinned;
this spike requires its inspected source layout and Python 3.12+ syntax support.

## What is reusable

* `WorkbenchConfig(args).config` supplies defaults, credentials, path handling
  and conditional configuration. It expects an argparse-shaped object and also
  configures the root logger; it is not a pure configuration loader.
* `workbench_utils.issue_request(config, method, path, ...)` returns a Requests
  response, applies authentication, retries and adaptive pause logic. It creates
  a session for each call, has logging side effects, and can call `sys.exit`.
* There is **no create_node helper** here: node payload construction and POST
  live inside entry-point `create()`. The response exposes the created nid.
* `create_media()` is reusable but returns a status integer, False or None,
  rather than an entity/result object. File-upload and media requests happen
  internally, so a status alone does not describe every partial failure.
* `create_terms()` owns CSV iteration and parent/child term handling; it forces
  term-specific config settings and uses shared utility functions.
* `update()` builds node field values and PATCHes; append semantics live in
  workbench_fields. `add_media()` iterates rows and calls create_media.
* `delete()` owns its interactive confirmation and node/media deletion loops.
  These tasks share global config/args and sometimes progress-bar state. This
  prototype invokes only create, never these other task entry points.

## Adapter and limits

`load_tasks()` parses the entry point with AST and executes only imports and
function definitions. Ordinary importing/runpy would execute argv parsing,
checks, logging setup, bootstrap, task dispatch and shutdown. AST extraction is
an intentionally brittle spike technique, not a stable integration contract.

We inject `config` and `args`, disable progress bars/cache, and explicitly disable
secondary tasks. Workbench's own create loop still builds fields, resolves
parents, writes the rollback journal and persists the node-ID map. The adapter
does not reproduce CLI preflight checks, bootstrap, archive extraction,
spreadsheet downloads, completion scripts or secondary-task orchestration.
Run normal Workbench checks separately before using a real generated bundle.
Secondary term/component/item steps must eventually be driven by the bundle
manifest, with checks and explicit dependency ordering.

Monkeypatches wrap the entry point's CSV iterator and both imported aliases and
utility-module request/media functions. Events report record start/finish,
created nid, node HTTP failures, media statuses/exceptions, HTTP responses, and
Workbench sleep durations (including adaptive pauses). A finished record means
iteration finished, not that all its entities succeeded. Skipped rows currently
have no distinct skip reason; paged children do not have independent record
identity. Low-level urllib3 retry sleeps do not pass through this pause hook.

A patched Session.send rejects every destination other than the exact HTTPS DEV
origin, including direct helper Requests calls, before transport. Redirects are
refused; requests default to a 60-second timeout, but retry backoff can extend
job duration. Remote media hosts are consequently unsupported. Bootstrap,
shutdown, prompts and input archives are rejected. This is a boundary for the
inspected trusted Workbench code, not a sandbox for arbitrary Python/plugins.

The Textual worker posts structured events with call_from_thread. Legacy stdout
is captured while the worker runs; upstream root logging still writes to its
configured log file. Events omit request bodies, auth and raw exception text.
Patches are process-global and restored after create: run only one job per
process. Quitting cannot safely interrupt a request or transaction and is not a
cancellation protocol. A run-completion event is not an aggregate success verdict.

## Upstream changes worth making

Move task functions into an importable module behind a guarded CLI main. Add
`run_task(config, event_sink, cancellation)` and explicit per-run context rather
than global args, environment, logger/cache and progress bar. Replace sys.exit
with typed exceptions. Extract create_node and return typed node/media/file
results, including partial failures and rollback data. Emit record skip/start/
complete, retry, pause and entity-created events at their source. Keep CLI
output as one event consumer. Add cancellation checks between requests/records,
and retain bounded request timeouts and durable rollback journaling.

## Windows and recommendation

uv can provision Python and sync this lock on Windows; launch with
`uv run --project python python python/spike.py ...` using Windows absolute paths.
External YAML paths and credential references must be regenerated for that
machine; macOS paths are not portable. Validate wheel availability for
cryptography/ruamel.yaml.clib, terminal keyboard handling, Unicode, and screen
behavior in Windows Terminal/PowerShell. This was tested on macOS/Python 3.14,
not Windows. Workbench's current setuptools package discovery does not establish
that its top-level modules and extensionless workbench script install as a usable
library; verify/fix packaging before relying on a wheel. The spike deliberately
loads the source checkout and lists its runtime dependencies separately.

Keep Rust's planning, precheck, bundle and rollback workflows. First add a
Workbench event hook/library seam and consume JSON events in the existing Rust
runner (or a small Python bridge process). A subprocess still offers useful
failure isolation; replacing log scraping does not require removing it. Textual
is viable if later UX experiments justify migrating the entire frontend, but
this one successful create does not justify duplicating Rust's existing logic.

## Rust ↔ Python bridge (PyO3)

Added a separate Cargo experiment in `python/rust-bridge/`, using PyO3 0.30.1.
It does not change the workspace manifests or the existing organise executable.
The Rust executable embeds CPython on a worker thread, imports `bridge_entry`,
and calls the same DEV-only Workbench adapter. A Rust `#[pyclass]` callable
receives Python event dictionaries, serializes them at the FFI boundary and sends
owned `serde_json::Value` events through `std::sync::mpsc` to the Rust main thread.
No Workbench child process or log parsing is used by the Rust worker.

The main thread can instead be the existing ratatui event loop. Python objects
stay on the worker; UI code receives owned Rust values. This prototype prints
those values; it is not yet wired into `sacda::run::Event` or bundle orchestration.
An explicit completion message carries Python errors back without relying on
Python garbage collection to close the channel. Raw exception contents are
suppressed. Workbench stdout is temporarily redirected to a spooled file to keep
it off a terminal UI. This and the Workbench patches require one job at a time.

### Reproduce

macOS/Linux (from repository root, after `uv sync --project python`):

```sh
PYO3_PYTHON="$PWD/python/.venv/bin/python" cargo build --manifest-path python/rust-bridge/Cargo.toml
uv run --project python python python/bridge_launch.py --demo
PYO3_PYTHON="$PWD/python/.venv/bin/python" cargo test --manifest-path python/rust-bridge/Cargo.toml
# Creates records: use a fresh DEV bundle, not an already ingested config.
uv run --project python python python/bridge_launch.py /path/to/workbench /path/to/dev/config.yml
```

PowerShell build setup uses
`$env:PYO3_PYTHON = (Resolve-Path python/.venv/Scripts/python.exe).Path` before
`cargo build --manifest-path python/rust-bridge/Cargo.toml`; launch commands are
otherwise the same. Windows has not been tested.

`bridge_launch.py` starts the experimental Rust executable with the uv environment's
Python module paths. It also puts the Python base directory/DLL directory on
Windows PATH. This launcher creates a Rust process; inside that process,
Rust→Workbench execution is in-process. The launcher is development scaffolding,
not a distribution solution. Embedded Python does not automatically activate the
venv's packages simply because PYO3_PYTHON selected its interpreter at build time.
Build and runtime must use a compatible CPython shared library and installed
Workbench dependencies. A standalone Rust binary therefore gains a Python
runtime/DLL dependency; uv alone does not package that runtime into the binary.

The callback/channel test passes and checks event order, nid, pause and media
failure propagation with synthetic events and no network. The executable's demo
also ran successfully on macOS/Python 3.14.3. This establishes the bridge mechanics,
not cancellation, production packaging or complete task coverage.

### Tradeoff

PyO3 gives direct calls, callbacks and typed Rust ownership without replacing the
Rust UI. The worker keeps Python execution off the Rust UI thread; it does not
remove Python's GIL or make Workbench reentrant. Hard cancellation becomes harder
than killing a child process: Python SystemExit can be returned as an error, but
native crashes and os._exit affect the Rust process too. For release portability
and failure isolation, a JSON-event subprocess remains the lower-risk first
integration. PyO3 is a viable opt-in backend once Workbench has a proper library
API and cancellation contract; it does not remove the adapter's existing limits.

References: [PyO3 embedding API](https://pyo3.rs/main/doc/pyo3/marker/struct.Python.html),
[building/distribution](https://pyo3.rs/main/building-and-distribution),
[features](https://pyo3.rs/v0.30.1/features.html).

### Live PyO3 result

The Rust executable also completed a real Workbench create through the embedded
interpreter on DEV: POST 201, structured `node_created` event with **nid 1580**,
then `record_finished` and `job_finished`. Node:
https://isle.dvnl.work/node/1580 . Identifier: `pyo3_spike_da552e7ba1f5`.
This is a second, uniquely named nodes-only fixture; no existing ingest was
replayed. It remains on DEV for inspection. Its isolated rollback files are
`/private/tmp/organise-pyo3-spike/rollback.2026_11_30_11_15_30.csv` and the adjacent
`.yml`; credentials stayed in the original gitignored g/ file. The live test did
not upload media or trigger an adaptive pause. One Rust bridge test and all four
Python safety/import checks passed after the bridge changes; `git diff --check`
also passed.
