import unittest
from unittest.mock import patch
import requests
from spike import require_dev, dev_transport, load_tasks
from pathlib import Path


class Boundaries(unittest.TestCase):
    def test_host_validation(self):
        require_dev('https://isle.dvnl.work/node')
        for url in ('http://isle.dvnl.work', 'https://test.dvnl.work',
                    'https://isle.dvnl.work.evil/node',
                    'https://isle.dvnl.work@evil/node', 'https://isle.dvnl.work:444'):
            with self.assertRaises(ValueError):
                require_dev(url)

    def test_transport_blocks_before_send_and_restores(self):
        original = requests.sessions.Session.send
        with dev_transport(lambda event: None):
            with self.assertRaises(ValueError):
                requests.post('https://prod.dvnl.work/node', auth=('fake', 'fake'))
        self.assertIs(requests.sessions.Session.send, original)

    def test_redirect_refused(self):
        response = requests.Response()
        response.status_code = 302
        with patch.object(requests.sessions.Session, 'send', return_value=response) as send:
            with dev_transport(lambda event: None):
                with self.assertRaises(RuntimeError):
                    requests.get('https://isle.dvnl.work/')
            self.assertFalse(send.call_args.kwargs['allow_redirects'])

    def test_cli_is_not_executed(self):
        root = Path('/Users/devnull/Projects/sasi/islandora_workbench')
        if not root.exists():
            self.skipTest('Local Workbench checkout unavailable')
        with patch('argparse.ArgumentParser.parse_args', side_effect=AssertionError):
            ns = load_tasks(root)
        self.assertTrue(callable(ns['create']))
        self.assertNotIn('config', ns)


if __name__ == '__main__':
    unittest.main()
