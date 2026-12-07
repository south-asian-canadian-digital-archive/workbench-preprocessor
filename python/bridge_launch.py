"""Launch the Rust experiment with uv's Python dependencies discoverable."""
import os
from pathlib import Path
import subprocess
import sys

root = Path(__file__).resolve().parent
binary = root / 'rust-bridge' / 'target' / 'debug' / (
    'organise-python-bridge-spike.exe' if os.name == 'nt' else 'organise-python-bridge-spike'
)
env = os.environ.copy()
env['PYTHONPATH'] = os.pathsep.join(str(Path(p).resolve()) for p in sys.path if p)
# Windows embedding also needs the selected interpreter's DLL on PATH.
env['PATH'] = os.pathsep.join([sys.base_prefix, str(Path(sys.base_prefix) / 'DLLs'), env.get('PATH', '')])
raise SystemExit(subprocess.call([str(binary), *sys.argv[1:]], env=env))
