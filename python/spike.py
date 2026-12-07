"""DEV-only, single-job Workbench adapter. See NOTES.md before running."""
import argparse
import ast
from contextlib import contextmanager, redirect_stdout
import io
import json
from pathlib import Path
import sys
from urllib.parse import urlsplit

DEV = 'https://isle.dvnl.work'


def require_dev(url):
    parsed = urlsplit(url)
    if (parsed.scheme, parsed.netloc) != ('https', 'isle.dvnl.work'):
        raise ValueError('Only https://isle.dvnl.work is allowed')


@contextmanager
def dev_transport(emit):
    # Covers Workbench helpers AND direct requests calls, including redirects.
    import requests
    original = requests.sessions.Session.send

    def send(session, request, **kwargs):
        require_dev(request.url)
        kwargs['allow_redirects'] = False
        if kwargs.get('timeout') is None:
            kwargs['timeout'] = 60
        response = original(session, request, **kwargs)
        emit({'kind': 'http', 'method': request.method,
              'status': response.status_code})
        if 300 <= response.status_code < 400:
            raise RuntimeError('Redirect refused')
        return response

    requests.sessions.Session.send = send
    try:
        yield
    finally:
        requests.sessions.Session.send = original


def load_tasks(root):
    """Compile only imports and function definitions; never execute CLI startup."""
    sys.path.insert(0, str(root))
    source = root / 'workbench'
    tree = ast.parse(source.read_text(), filename=str(source))
    tree.body = [node for node in tree.body
                 if isinstance(node, (ast.Import, ast.ImportFrom, ast.FunctionDef))]
    namespace = {'__name__': 'workbench_spike', '__file__': str(source)}
    exec(compile(tree, str(source), 'exec'), namespace)
    return namespace


def run(root, path, emit):
    from ruamel.yaml import YAML
    path = path.resolve()
    raw = YAML(typ='safe').load(path.read_text())
    require_dev(raw['host'])
    if raw['task'] != 'create':
        raise ValueError('Spike supports only create')
    if any(key in raw for key in ('username', 'password')):
        raise ValueError('Keep credentials in g/credentials-*.yml')
    # Config must explicitly point to the existing gitignored credential file.
    credential = Path(raw['credentials_file_path']).expanduser().resolve()
    if credential.parent.name != 'g' or not credential.name.startswith('credentials-'):
        raise ValueError('Expected g/credentials-*.yml')
    for key in ('bootstrap', 'shutdown', 'user_prompts', 'input_data_zip_archives'):
        if raw.get(key):
            raise ValueError(f'{key} unsupported in spike')
    ns = load_tasks(root)
    import workbench_utils as utils
    from WorkbenchConfig import WorkbenchConfig
    args = argparse.Namespace(config=str(path), check=False, get_csv_template=False)
    with dev_transport(emit):
        config = WorkbenchConfig(args).config
        require_dev(config['host'])
        config.update(progress_bar=False, show_percentage_of_csv_input_processed=False,
                      secondary_tasks=None, enable_http_cache=False)
        ns.update(config=config, args=args)
        current = {'record': None}
        original_csv = ns['get_csv_data']
        original_request = utils.issue_request
        original_media = utils.create_media
        original_time = utils.time

        class Clock:
            def __getattr__(self, name):
                return getattr(original_time, name)
            def sleep(self, seconds):
                emit({'kind': 'pause', 'seconds': seconds, **current})
                original_time.sleep(seconds)

        utils.time = Clock()

        class Rows:
            def __init__(self, reader):
                self.reader = reader
                self.fieldnames = reader.fieldnames
            def __iter__(self):
                for row in self.reader:
                    current['record'] = row[config['id_field']]
                    emit({'kind': 'record_started', **current})
                    yield row
                    emit({'kind': 'record_finished', **current})

        def request(*a, **kw):
            response = original_request(*a, **kw)
            method = a[1] if len(a) > 1 else kw['method']
            endpoint = a[2] if len(a) > 2 else kw['path']
            if method.upper() == 'POST' and endpoint.startswith('/node?'):
                event = {'kind': 'node_created' if response.status_code == 201
                         else 'node_failed', **current, 'status': response.status_code}
                if response.status_code == 201:
                    event['nid'] = response.json()['nid'][0]['value']
                emit(event)
            return response

        def media(*a, **kw):
            try:
                status = original_media(*a, **kw)
            except (Exception, SystemExit):
                emit({'kind': 'media_failed', **current})
                raise
            emit({'kind': 'media_finished', **current, 'status': status,
                  'ok': isinstance(status, int) and not isinstance(status, bool)
                        and 200 <= status < 300})
            return status

        ns['get_csv_data'] = lambda cfg: Rows(original_csv(cfg))
        ns['issue_request'] = utils.issue_request = request
        ns['create_media'] = utils.create_media = media
        try:
            # Preserve Workbench's parent mapping, rollback and field processing.
            ns['create']()
        finally:
            utils.issue_request = original_request
            utils.create_media = original_media
            utils.time = original_time
    emit({'kind': 'job_finished'})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--workbench', type=Path, required=True)
    parser.add_argument('--config', type=Path, required=True)
    parser.add_argument('--headless', action='store_true')
    options = parser.parse_args()
    if options.headless:
        run(options.workbench.resolve(), options.config,
            lambda event: print(json.dumps(event), flush=True))
        return
    from textual.app import App, ComposeResult
    from textual.widgets import Header, Footer, RichLog, Static
    from textual import work

    class Spike(App):
        BINDINGS = [('q', 'quit', 'Quit (in-flight request may finish)')]
        def compose(self) -> ComposeResult:
            yield Header()
            yield Static('DEV create spike • events from in-process Workbench')
            yield RichLog(id='events')
            yield Footer()
        def on_mount(self):
            self.ingest()
        @work(thread=True, exclusive=True)
        def ingest(self):
            def emit(event):
                self.call_from_thread(self.query_one(RichLog).write, json.dumps(event))
            try:
                with redirect_stdout(io.StringIO()):
                    run(options.workbench.resolve(), options.config, emit)
            except (Exception, SystemExit) as exc:
                # Avoid displaying request/config exception contents (credentials).
                emit({'kind': 'job_failed', 'error_type': type(exc).__name__})

    Spike().run()


if __name__ == '__main__':
    main()
