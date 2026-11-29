"""合成测试：本地回环假订阅服务，不联网、不接触真实节点或内核。"""
import base64
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import sync  # noqa: E402

MARKER = 'SYNTHETIC_PRIVATE_MARKER'


def b64(data):
    return base64.b64encode(data.encode() if isinstance(data, str) else data).decode()


def ss(password=MARKER, host='example.com', port=8388):
    return f"ss://{b64(f'aes-256-gcm:{password}@{host}:{port}')}#ss-node"


def vmess(host='example.net', port=443, uuid=MARKER):
    payload = json.dumps({'add': host, 'port': str(port), 'id': uuid, 'ps': 'vm'})
    return f'ss://x' if False else f'vmess://{b64(payload)}'


def trojan(password=MARKER, host='example.org', port=443):
    return f'trojan://{password}@{host}:{port}#trojan-node'


def vless(uuid=MARKER, host='example.edu', port=443):
    return f'vless://{uuid}@{host}:{port}?encryption=none#vless-node'


def run(args, stdin=None, timeout=30):
    return subprocess.run([sys.executable, '-I', '-B', str(HERE / 'sync.py'), *args],
                          input=stdin, capture_output=True, timeout=timeout)


def serve(routes):
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            status, body, extra = routes.get(self.path, (404, b'not found', {}))
            self.send_response(status)
            for key, value in extra.items():
                self.send_header(key, value)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


class Parse(unittest.TestCase):
    def test_plain_list_three_schemes(self):
        body = '\n'.join([ss(), trojan(), vless(), '']).encode()
        out = sync.parse_subscription(body)
        self.assertEqual([n['scheme'] for n in out['nodes']], ['ss', 'trojan', 'vless'])
        self.assertEqual(out['counts'], {'parsed': 3, 'skipped': 0, 'duplicates': 0})

    def test_base64_wrapped_subscription(self):
        body = b64('\n'.join([ss(port=1), trojan(port=2)]) + '\n').encode()
        out = sync.parse_subscription(body)
        self.assertEqual([n['port'] for n in out['nodes']], [1, 2])

    def test_vmess_json_payload(self):
        out = sync.parse_subscription(vmess().encode())
        self.assertEqual((out['nodes'][0]['host'], out['nodes'][0]['port']), ('example.net', 443))

    def test_duplicate_nodes_are_counted_once(self):
        out = sync.parse_subscription('\n'.join([ss(), ss(), ss()]).encode())
        self.assertEqual((len(out['nodes']), out['counts']['duplicates']), (1, 2))

    def test_unsupported_lines_are_skipped_not_echoed(self):
        body = '\n'.join(['ss://', 'http://example.com/x', 'vmess://%%%', trojan()]).encode()
        out = sync.parse_subscription(body)
        self.assertEqual(out['counts']['skipped'], 3)
        self.assertEqual(out['skippedLines'], [1, 2, 3])
        self.assertNotIn('example.com/x', json.dumps(out))

    def test_name_control_characters_are_stripped(self):
        out = sync.parse_subscription(f'trojan://{MARKER}@example.org:443#a\tb\x01c'.encode())
        self.assertEqual(out['nodes'][0]['name'], 'abc')

    def test_empty_and_comment_only_is_not_a_list(self):
        for body in (b'', b'# only\n# comments\n'):
            with self.assertRaises(sync.Unsupported):
                sync.parse_subscription(body)

    def test_node_cap_refuses(self):
        lines = '\n'.join(ss(port=1000 + i) for i in range(sync.MAX_NODES + 1))
        with self.assertRaises(sync.Unsupported):
            sync.parse_subscription(lines.encode())

    def test_credentials_never_appear_in_the_inventory(self):
        out = sync.parse_subscription('\n'.join([ss(), vmess(), trojan()]).encode())
        text = json.dumps(out)
        self.assertNotIn(MARKER, text)
        self.assertEqual(len({n['credentialSha256'] for n in out['nodes']}), 3)


class Clash(unittest.TestCase):
    YAML = """proxies:
  - name: "香港 01"
    type: http
    server: 1.2.3.4
    port: 8080
    username: user
    password: "p@ss #x"
  - {name: socks, type: socks5, server: 5.6.7.8, port: 1080}
  - name: ss1
    type: ss
    server: 9.9.9.9
    port: 443
    cipher: aes-256-gcm
    password: secret
  - name: unsupported
    type: hysteria2
    server: 8.8.8.8
    port: 443
proxy-groups:
  - name: auto
    type: url-test
"""

    def test_parses_proxies_block(self):
        result, _ = sync.analyze(self.YAML.encode())
        self.assertEqual([node['scheme'] for node in result['nodes']], ['http', 'socks5', 'ss'])
        self.assertEqual(result['counts'], {'parsed': 3, 'skipped': 1, 'duplicates': 0})
        self.assertEqual(result['nodes'][0]['name'], '香港 01')

    def test_parses_base64_wrapped_yaml(self):
        result, _ = sync.analyze(base64.b64encode(self.YAML.encode()))
        self.assertEqual(result['counts']['parsed'], 3)

    def test_empty_proxies_is_rejected(self):
        with self.assertRaises(sync.Unsupported):
            sync.analyze(b'proxies: []\n')

    def test_sidecar_keeps_only_supported_schemes(self):
        result, _ = sync.analyze(self.YAML.encode())
        nodes = sync.sidecar_nodes(result, 'g')['nodes']
        self.assertEqual([node['protocol'] for node in nodes], ['http', 'socks5'])


class AllowHosts(unittest.TestCase):
    def test_exact_and_parent_domain(self):
        sync.check_url('https://sub.example.com/sub', ['example.com'], False)
        sync.check_url('https://example.com/sub', ['example.com'], False)
        with self.assertRaises(sync.Unsupported):
            sync.check_url('https://evil-example.com/sub', ['example.com'], False)

    def test_leading_dot_is_tolerated(self):
        sync.check_url('https://a.example.com/sub', ['.example.com'], False)


class Fetch(unittest.TestCase):
    def test_https_is_required(self):
        state = {'url': 'http://example.com/sub', 'allowHosts': ['example.com']}
        with self.assertRaises(sync.Unsupported):
            sync.fetch(state['url'], state['allowHosts'], False)

    def test_host_must_be_allowlisted(self):
        with self.assertRaises(sync.Unsupported):
            sync.check_url('http://127.0.0.1:1/sub', ['other.example'], True)

    def test_credentials_in_url_are_refused(self):
        with self.assertRaises(sync.Invalid):
            sync.check_url('https://user:pw@example.com/sub', ['example.com'], False)

    def test_local_http_requires_explicit_switch(self):
        server = serve({'/sub': (200, '\n'.join([ss(port=1080), trojan(port=1081)]).encode(), {})})
        try:
            url = f"http://127.0.0.1:{server.server_address[1]}/sub"
            with self.assertRaises(sync.Unsupported):
                sync.fetch(url, ['127.0.0.1'], False)
            body = sync.fetch(url, ['127.0.0.1'], True)
            self.assertEqual(sync.parse_subscription(body)['counts']['parsed'], 2)
        finally:
            server.shutdown()

    def test_cross_origin_redirect_is_refused(self):
        target = serve({'/sub': (200, ss().encode(), {})})
        source = serve({'/go': (302, b'', {'Location': f"http://127.0.0.1:{target.server_address[1]}/sub"})})
        try:
            url = f"http://127.0.0.1:{source.server_address[1]}/go"
            with self.assertRaises(sync.Unsupported):
                sync.fetch(url, ['127.0.0.1'], True)
        finally:
            source.shutdown()
            target.shutdown()

    def test_oversized_body_is_refused(self):
        server = serve({'/big': (200, b'a' * (sync.MAX_BODY + 1), {})})
        try:
            url = f"http://127.0.0.1:{server.server_address[1]}/big"
            with self.assertRaises(sync.Unsupported):
                sync.fetch(url, ['127.0.0.1'], True)
        finally:
            server.shutdown()

    def test_error_status_does_not_read_the_body(self):
        server = serve({'/no': (403, MARKER.encode(), {})})
        try:
            url = f"http://127.0.0.1:{server.server_address[1]}/no"
            with self.assertRaises(sync.Unsupported) as caught:
                sync.fetch(url, ['127.0.0.1'], True)
            self.assertNotIn(MARKER, str(caught.exception))
        finally:
            server.shutdown()


class Cli(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)

    def write(self, name, data):
        path = self.root / name
        if isinstance(data, bytes):
            path.write_bytes(data)
        else:
            path.write_text(data, encoding='utf-8')
        return path

    def test_parse_writes_inventory_and_only_optional_secrets(self):
        source = self.write('body.txt', '\n'.join([ss(), trojan()]))
        out = self.root / 'out'
        p = run(['parse', '--in', str(source), '--out', str(out)])
        self.assertEqual((p.returncode, p.stderr), (0, b''))
        self.assertNotIn(MARKER.encode(), p.stdout)
        written = json.loads((out / 'nodes.json').read_bytes())
        self.assertEqual(written['counts']['parsed'], 2)
        self.assertFalse((out / 'nodes.secret.txt').exists())

        p = run(['parse', '--in', str(source), '--out', str(out), '--store-raw'])
        self.assertEqual(p.returncode, 0)
        secret = out / 'nodes.secret.txt'
        self.assertIn(MARKER, secret.read_text(encoding='utf-8'))
        if os.name == 'posix':
            self.assertEqual(secret.stat().st_mode & 0o777, 0o600)

    def test_http_proxy_uri_and_sidecar_export(self):
        lines = ['http://user:pass@proxy.example:8080#hp',
                 'socks5://proxy.example:1080#sp',
                 'ss://' + b64('aes-256-gcm:secret@example.com:8388') + '#ss']
        source = self.write('body.txt', chr(10).join(lines))
        out = self.root / 'out'
        sidecar = self.root / 'generated.json'
        p = run(['parse', '--in', str(source), '--out', str(out), '--emit-sidecar', str(sidecar)])
        self.assertEqual((p.returncode, p.stderr), (0, b''))
        inventory = json.loads((out / 'nodes.json').read_bytes())
        self.assertEqual(inventory['counts']['parsed'], 3)
        self.assertNotIn('user', json.dumps(inventory))
        exported = json.loads(sidecar.read_bytes())
        self.assertEqual([n['protocol'] for n in exported['nodes']], ['http', 'socks5'])
        http = exported['nodes'][0]
        self.assertEqual((http['username'], http['password']), ('user', 'pass'))
        self.assertNotIn('aes-256-gcm', json.dumps(exported))
        if os.name == 'posix':
            self.assertEqual(sidecar.stat().st_mode & 0o777, 0o600)

    def test_failed_parse_leaves_no_output(self):
        source = self.write('body.txt', 'not a subscription at all')
        out = self.root / 'out'
        p = run(['parse', '--in', str(source), '--out', str(out)])
        self.assertEqual((p.returncode, p.stdout), (3, b''))
        self.assertFalse(out.exists())

    def test_state_file_is_strict(self):
        for state in ({'url': 'https://example.com/s', 'allowHosts': []},
                      {'url': 'https://example.com/s', 'allowHosts': ['example.com'], 'x': 1},
                      {'url': 1, 'allowHosts': ['example.com']}):
            path = self.write('state.json', json.dumps(state))
            p = run(['fetch', '--state', str(path), '--out', str(self.root / 'o')])
            self.assertEqual((p.returncode, p.stdout), (2, b''))

    def test_verify_artifact(self):
        artifact = self.write('kernel', b'synthetic kernel bytes')
        good = hashlib.sha256(b'synthetic kernel bytes').hexdigest()
        p = run(['verify', '--file', str(artifact), '--sha256', good])
        self.assertEqual((p.returncode, p.stderr), (0, b''))
        self.assertEqual(json.loads(p.stdout)['bytes'], 22)
        p = run(['verify', '--file', str(artifact), '--sha256', '0' * 64])
        self.assertEqual((p.returncode, p.stdout), (3, b''))
        p = run(['verify', '--file', str(artifact), '--sha256', 'F' * 64])
        self.assertEqual(p.returncode, 2)

    def test_fetch_end_to_end_with_allowlist(self):
        server = serve({'/sub': (200, '\n'.join([ss(port=9000), vless(port=9001)]).encode(), {})})
        try:
            state = self.write('state.json', json.dumps({
                'url': f"http://127.0.0.1:{server.server_address[1]}/sub",
                'allowHosts': ['127.0.0.1']}))
            out = self.root / 'out'
            p = run(['fetch', '--state', str(state), '--out', str(out), '--allow-local-http'])
            self.assertEqual((p.returncode, p.stderr), (0, b''))
            written = json.loads((out / 'nodes.json').read_bytes())
            self.assertEqual(written['counts']['parsed'], 2)
            self.assertNotIn(MARKER.encode(), p.stdout)
        finally:
            server.shutdown()


if __name__ == '__main__':
    unittest.main(verbosity=2)