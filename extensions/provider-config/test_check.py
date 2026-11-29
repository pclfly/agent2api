"""合成测试：不联网、不建提供商、不写任何配置。"""
import json
import subprocess
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import check  # noqa: E402


def config(**patch):
    base = {'name': '合成上游', 'protocol': 'chat_completions', 'baseUrl': 'https://api.example.com/v1'}
    base.update(patch)
    return base


class Tests(unittest.TestCase):
    def ok(self, payload):
        return check.check(payload)

    def bad(self, payload, kind=check.Invalid):
        with self.assertRaises(kind):
            check.check(payload)

    def test_minimal_config_normalizes(self):
        out = self.ok(config(baseUrl='https://api.example.com/v1/'))
        self.assertEqual(out['recommendation'], 'custom-provider')
        self.assertEqual(out['normalized']['baseUrl'], 'https://api.example.com/v1')
        self.assertEqual(out['warnings'], [])
        self.assertEqual(out['normalized']['protocol'], 'chat_completions')

    def test_all_five_protocols_accepted(self):
        for protocol in check.PROTOCOLS:
            self.assertEqual(self.ok(config(protocol=protocol))['normalized']['protocol'], protocol)

    def test_action_names_are_not_protocols(self):
        for protocol in ('bedrock_converse', 'vertex_gemini'):
            with self.assertRaises(check.Invalid):
                check.check(config(protocol=protocol))

    def test_unknown_protocol_rejected(self):
        self.bad(config(protocol='grpc'))

    def test_name_limits_and_trim(self):
        self.assertEqual(self.ok(config(name='  合成  '))['normalized']['name'], '合成')
        self.bad(config(name=''))
        self.bad(config(name='x' * 65))

    def test_base_url_rules(self):
        self.bad(config(baseUrl=''))
        self.bad(config(baseUrl='ftp://api.example.com'))
        self.bad(config(baseUrl='https://'))
        out = self.ok(config(baseUrl='https://api.example.com/v1?x=1'))
        self.assertIn('base-url-has-query-or-credentials', out['warnings'])
        self.assertEqual(self.ok(config(baseUrl='http://127.0.0.1:8080/v1'))['warnings'], [])
        self.assertIn('base-url-not-https', self.ok(config(baseUrl='http://api.example.com/v1'))['warnings'])

    def test_suffix_rules(self):
        self.assertEqual(self.ok(config(urlSuffix='?beta=true'))['normalized']['urlSuffix'], '?beta=true')
        for bad in ('beta=true', '?a b', '?' + 'x' * 128):
            self.bad(config(urlSuffix=bad))

    def test_headers_limits_and_secret_warnings(self):
        out = self.ok(config(headers={'Anthropic-Beta': 'tools-2024', 'Authorization': 'Bearer synthetic'}))
        self.assertEqual(sorted(out['warnings']), ['authorization-belongs-to-account'])
        for bad in ({'A B': 'x'}, {'A': ''}, {'A' * 65: 'x'}, {'A': 'x' * 513},
                    {'a:b': 'x'}, dict(('h%d' % i, 'v') for i in range(17))):
            self.bad(config(headers=bad))

    def test_credential_like_header_value_is_only_a_warning(self):
        out = self.ok(config(headers={'X-Trace': 'sk-synthetic-marker'}))
        self.assertIn('credential-like-header-value', out['warnings'])
        self.assertNotIn('sk-synthetic-marker', json.dumps(out))

    def test_enums(self):
        self.assertEqual(self.ok(config(anthropicToolType='CUSTOM'))['normalized']['anthropicToolType'], 'custom')
        self.assertEqual(self.ok(config(clientEmulation='OpenCode'))['normalized']['clientEmulation'], 'opencode')
        self.assertEqual(self.ok(config(balanceScheme='zhipu'))['normalized']['balanceScheme'], 'zhipu')
        for field, value in (('anthropicToolType', 'tool'), ('clientEmulation', 'cline'),
                             ('balanceScheme', 'unknown')):
            self.bad(config(**{field: value}))

    def test_api_key_and_unknown_fields_are_refused(self):
        self.bad(config(apiKey='synthetic'))
        self.bad(config(models=[]))

    def test_cli_contract(self):
        good = subprocess.run([sys.executable, '-I', '-B', str(HERE / 'check.py')],
                              input=json.dumps(config()).encode(), capture_output=True, timeout=15)
        self.assertEqual((good.returncode, good.stderr), (0, b''))
        self.assertEqual(json.loads(good.stdout)['recommendation'], 'custom-provider')
        for protocol in ('bedrock', 'vertex'):
            native = subprocess.run([sys.executable, '-I', '-B', str(HERE / 'check.py')],
                                    input=json.dumps(config(protocol=protocol)).encode(),
                                    capture_output=True, timeout=15)
            self.assertEqual((native.returncode, native.stderr), (0, b''), protocol)
        invalid = subprocess.run([sys.executable, '-I', '-B', str(HERE / 'check.py')],
                                 input=b'{"name":1}', capture_output=True, timeout=15)
        self.assertEqual((invalid.returncode, invalid.stdout), (2, b''))


if __name__ == '__main__':
    unittest.main(verbosity=2)