"""Small Python entry point for the embedded Rust worker."""
from contextlib import redirect_stdout
from pathlib import Path
import tempfile


def run(root, config, emit):
    from spike import run as create
    # Workbench's legacy stdout must not write over the Rust TUI. Spool instead
    # of keeping an unbounded in-memory string during long jobs.
    with tempfile.TemporaryFile(mode='w+') as output, redirect_stdout(output):
        create(Path(root).resolve(), Path(config).resolve(), emit)


def demo(emit):
    """No network or credentials; exercises the real Rust callback/channel."""
    for event in (
        {'kind': 'record_started', 'record': 'bridge-demo'},
        {'kind': 'node_created', 'record': 'bridge-demo', 'nid': 123},
        {'kind': 'pause', 'seconds': 0},
        {'kind': 'media_failed', 'record': 'bridge-demo'},
        {'kind': 'job_finished'},
    ):
        emit(event)
