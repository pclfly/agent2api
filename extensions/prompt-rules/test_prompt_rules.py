"""合成黑盒测试（标准库）。参见 README 的等价性范围和 Rust 固定版本定位。"""
import copy
import itertools
import json
from pathlib import Path
import subprocess
import sys
import unittest

HERE = Path(__file__).resolve().parent
REV = 'f' * 64  # 合成并发版本值，不是任何目标机的 revision
WF = str.maketrans('ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz')


def content(mode='append', text='合成正文'):
    return dict(promptMode=mode, promptFile='', promptText=text,
                promptSource='none' if mode == 'passthrough' else 'inline', promptFileError=None)


def line_count(text):
    return text.count('\n') + int(bool(text) and not text.endswith('\n'))


def row(mode='custom', text='合成覆盖', scope=None):
    return dict(content(mode, text), promptLines=line_count(text), promptModels=scope)


def snapshot(providers=None, mode='append', text='合成正文'):
    return dict(content(mode, text), promptLines=line_count(text),
                degradeActive=False, degradeUntil=0, degradeUntilText='',
                promptProviderOptions=[], promptGateway={}, promptGatewayText={},
                promptProviders={} if providers is None else providers)


def invoke(data, args=('--revision', REV)):
    if not isinstance(data, bytes):
        data = json.dumps(data, ensure_ascii=False).encode()
    return subprocess.run([sys.executable, '-I', '-B', str(HERE / 'convert.py'), *args],
                          input=data, capture_output=True, cwd=HERE, timeout=15)


# 两个独立的“选择哪份正文”预言机；不模拟请求、上游行为或实际插件。
def legacy(snap, provider, upstream):
    source = snap['promptProviders'].get(provider, snap)
    ids = source.get('promptModels')
    if ids is not None and not any(x.strip().translate(WF) == upstream.strip().translate(WF) for x in ids):
        return None
    return source['promptMode'], source['promptText']


def official(config, provider, requested, upstream):
    values = {'provider': provider, 'model': requested, 'upstream_model': upstream}
    for rule in config['rules']:
        if not rule['enabled'] or not rule['conditions']:
            continue
        matches = []
        for condition in rule['conditions']:
            assert condition['op'] == 'is'
            actual, options = values[condition['field']], condition['values']
            if condition['field'] != 'provider':
                assert len(options) <= 1
            matches.append(bool(actual) and any(actual.translate(WF) == x.translate(WF) for x in options))
        if (all if rule['logic'] == 'all' else any)(matches):
            return rule['mode'], rule['text']
    return config['fallback']['mode'], config['fallback']['text']


def action(choice, degraded):
    if choice is None:
        return 'unchanged'
    mode, text = choice
    if mode != 'custom' and degraded:
        return 'degraded-replacement'
    return 'unchanged' if mode == 'passthrough' else (mode, text)


class Tests(unittest.TestCase):
    def success(self, payload, args=('--revision', REV)):
        p = invoke(payload, args)
        self.assertEqual((p.returncode, p.stderr), (0, b''))
        return json.loads(p.stdout)

    def reject(self, payload, status, args=('--revision', REV)):
        p = invoke(payload, args)
        self.assertEqual((p.returncode, p.stdout), (status, b''))
        self.assertTrue(p.stderr.decode('utf-8').strip())
        return p.stderr.decode('utf-8')

    def test_example_exact_save_shape(self):
        req = self.success((HERE / 'example.synthetic.json').read_bytes())
        self.assertEqual(set(req), {'config', 'revision'})
        self.assertEqual(req['revision'], REV)
        cfg = req['config']
        self.assertEqual(set(cfg), {'rules', 'fallback'})
        self.assertEqual(cfg['fallback'], {'mode': 'append', 'file': '', 'text': '合成全局：回答分成两段。'})
        self.assertEqual(cfg['rules'], [{'id': 'legacy-provider-1', 'name': '提供商 101', 'enabled': True,
            'logic': 'all', 'conditions': [{'id': 'p-1', 'field': 'provider', 'op': 'is', 'values': ['101']}],
            'mode': 'custom', 'text': '合成专用：只给小标题。', 'file': ''}])

    def test_global_only_three_modes(self):
        for mode, text in [('custom', '样本'), ('append', '一\r\n二'), ('passthrough', ''), ('passthrough', '原先存下的合成草稿')]:
            s = snapshot(mode=mode, text=text)
            cfg = self.success(s)['config']
            self.assertEqual(cfg, {'rules': [], 'fallback': {'mode': mode, 'file': '', 'text': text}})

    def test_supported_domain_differential(self):
        overrides = {'101': row(), '202': row('passthrough', '保留的合成草稿'), '12': row()}
        s, cfg = snapshot(overrides), self.success(snapshot(overrides))['config']
        for p, requested, wire, degraded in itertools.product(
            ('12', '101', '202', '3', 'a', 'Ａ-2', '12 ', ''), ('alias', 'out', ''),
            ('out', 'alias', '', ' Out ', '未来新增'), (False, True)):
            old = legacy(s, p, wire)
            new = official(cfg, p, requested, wire)
            self.assertEqual(new, old)
            self.assertEqual(action(new, degraded), action(old, degraded))

    def test_order_deterministic_and_stable(self):
        ids = ('001', '700', '004')
        first = self.success(snapshot({k: row(text=k) for k in ids}))
        reversed_ = self.success(snapshot({k: row(text=k) for k in reversed(ids)}))
        self.assertEqual(first, reversed_)
        self.assertEqual([x['text'] for x in first['config']['rules']], sorted(ids))

    def test_same_case_class_must_be_complete(self):
        # 旧逐家表可以保存任意有效 plugin ID，新 matcher 大小写不敏感。
        for keys in [('q',), ('Q',), ('xY', 'Xy', 'XY')]:
            self.reject(snapshot({k: row() for k in keys}), 3)
        group = {k: row() for k in ('xY', 'Xy', 'XY', 'xy')}
        self.assertEqual(len(self.success(snapshot(group))['config']['rules']), 1)
        group['Xy'] = row(text='不同合成正文')
        self.reject(snapshot(group), 3)

    def test_provider_not_trimmed_or_unicode_folded(self):
        for p in ('', ' 123', '12/3', 'K', 'Ａ', '1' * 129, 'id\n'):
            self.reject(snapshot({p: row()}), 3)
        self.assertEqual(len(self.success(snapshot({'2' * 128: row()}))['config']['rules']), 1)

    def test_array_scope_refused_even_with_passthrough_fallback(self):
        for scope in ([], ['Wire-X'], ['wire-x', 'WIRE-X'], [' a '], ['*'], ['new?']):
            s = snapshot({'101': row(scope=scope)}, mode='passthrough', text='')
            self.reject(s, 3)
            s['degradeActive'] = False
            self.reject(s, 3)

    def test_model_counterexample(self):
        s = snapshot({'101': row(scope=['Out-X'])})
        self.assertEqual(legacy(s, '101', ' out-x '), ('custom', '合成覆盖'))
        self.assertIsNone(legacy(s, '101', 'alias'))
        self.assertIsNone(legacy(s, '101', ''))
        self.assertEqual(legacy(s, '202', 'Out-X'), ('append', '合成正文'))
        # 正向条件放在前，provider 兜底放在后。命中上游模型而非入站别名，但不能表示 None。
        p = {'field': 'provider', 'op': 'is', 'values': ['101']}
        m = {'field': 'upstream_model', 'op': 'is', 'values': ['Out-X']}
        yes = {'enabled': True, 'logic': 'all', 'mode': 'custom', 'text': '合成覆盖', 'conditions': [p, m]}
        no = {'enabled': True, 'logic': 'all', 'mode': 'passthrough', 'text': '', 'conditions': [p]}
        cfg = {'rules': [yes, no], 'fallback': {'mode': 'append', 'text': '合成正文'}}
        self.assertEqual(official(cfg, '101', 'alias', 'OUT-X'), ('custom', '合成覆盖'))
        selected = official(cfg, '101', 'OUT-X', 'alias')
        self.assertEqual(action(selected, False), action(None, False))
        self.assertNotEqual(action(selected, True), action(None, True))
        self.assertEqual(official(cfg, '101', 'alias', ' out-x '), ('passthrough', ''))
        self.assertEqual(official({**cfg, 'rules': [no, yes]}, '101', 'alias', 'OUT-X'), ('passthrough', ''))
        for unmatchable in ({**no, 'enabled': False}, {**no, 'conditions': []}, {**no, 'conditions': [{**p, 'values': []}]}):
            self.assertEqual(official({**cfg, 'rules': [yes, unmatchable]}, '101', 'OUT-X', ''), ('append', '合成正文'))

    def test_missing_scope_in_get_not_assumed_null(self):
        r = row(); del r['promptModels']
        self.reject(snapshot({'101': r}), 2)

    def test_invalid_model_scope_not_converted_to_all(self):
        for scope in ('all', {}, True, [2], ['  '], ['x' * 2049], ['x'] * 10_001):
            self.reject(snapshot({'101': row(scope=scope)}), 2)

    def test_no_migration_of_files_or_builtin_text(self):
        for patch in ({'promptFile': './nonexistent-test-file'}, {'promptSource': 'file'},
                      {'promptSource': 'builtin'}, {'promptFileError': '合成读取错误'}):
            self.reject(dict(snapshot(), **patch), 3)
            self.reject(snapshot({'101': dict(row(), **patch)}), 3)
        self.reject(dict(snapshot(), promptFile='.env'), 3)

    def test_full_snapshot_required(self):
        for val in ({}, {'promptMode': 'append'}, {'success': False, 'data': snapshot()},
                    {'success': 1, 'data': snapshot()}, dict(snapshot(), promptProviders=None),
                    snapshot({'101': None}), dict(snapshot(), promptModels=[]),
                    dict(snapshot(), config={'rules': []}), dict(snapshot(), revision=REV)):
            self.reject(val, 2)

    def test_text_mode_source_types(self):
        for patch in ({'promptMode': 'APPEND'}, {'promptText': None}, {'promptText': '  '}, {'promptText': ''},
                      {'promptSource': 'none'}, {'promptFile': None}, {'promptFileError': False},
                      {'promptLines': True}, {'promptLines': 1.0}, {'promptLines': 2}):
            self.reject(dict(snapshot(), **patch), 2)
        self.reject(dict(snapshot(mode='passthrough', text='文'), promptSource='inline'), 2)

    def test_trim_and_line_counts(self):
        self.reject(dict(snapshot(), promptText='\u3000正文'), 2)  # 全局 string_field 会 trim
        for text in ('\u3000样本\u3000', 'A\r\nB\n', 'A\rB', '\x1c', '第一行\n\n第三行'):
            r = row(text=text); r['promptLines'] = text.count('\n') + int(not text.endswith('\n'))
            self.assertEqual(self.success(snapshot({'101': r}))['config']['rules'][0]['text'], text)

    def test_gateway_options_not_touched(self):
        self.reject(dict(snapshot(), promptGateway={'101': False}), 3)
        self.reject(dict(snapshot(), promptGatewayText={'101': {'stable': '合成片段'}}), 3)
        self.reject(dict(snapshot(), promptGateway=None), 2)
        s = dict(snapshot(), promptProviderOptions=[{'id': '111', 'label': '纯合成候选'}],
                 degradeActive=True, degradeUntil=10, degradeUntilText='合成时间')
        self.assertNotIn('纯合成候选', str(self.success(s)))

    def test_all_or_nothing_and_no_echo(self):
        marker = 'SYNTHETIC_PRIVATE_MARKER'
        s = snapshot({'101': row(text=marker), '202': row(text=marker, scope=[])})
        self.assertNotIn(marker, self.reject(s, 3))
        s['promptProviders']['202'] = dict(row(), **{marker: marker})
        self.assertNotIn(marker, self.reject(s, 2))

    def test_json_duplicate_and_nonfinite(self):
        self.reject(b'{"promptMode":null,"promptMode":"custom"}', 2)
        data = json.dumps(snapshot({'100': row()})).replace('"100":', '"100":null,"100":')
        self.reject(data.encode(), 2)
        for bad in (b'null', b'', b'{', b'[NaN]', b'Infinity', b'[1e999]', b'"\\ud800"', b'\xff'):
            self.reject(bad, 2)

    def test_limits_rules_and_bytes(self):
        self.assertEqual(len(self.success(snapshot({str(i): row() for i in range(200)}))['config']['rules']), 200)
        self.reject(snapshot({str(i): row() for i in range(201)}), 3)
        self.reject(dict(snapshot(), promptText='界' * (1_048_576 // 3 + 1)), 3)
        self.assertEqual(len(self.success(dict(snapshot(), promptText='x' * 1_048_576))['config']['fallback']['text']), 1_048_576)
        self.reject(b' ' * (4 * 1024 * 1024 + 1), 3)

    def test_no_invented_revision_or_file_argument(self):
        for args in ((), ('--revision', ''), ('--revision', 'not-a-revision'), ('--revision', 'F' * 64),
                     ('--revision', REV, 'input.json'), ('--file', 'input.json')):
            self.reject(snapshot(), 2, args)
        self.assertEqual(self.success(snapshot(), ('--revision', '0' * 64))['revision'], '0' * 64)

    def test_utf8_bom_and_complete_get(self):
        data = (HERE / 'example.synthetic.json').read_bytes()
        self.assertEqual(self.success(b'\xef\xbb\xbf' + data), self.success(json.loads(data)['data']))


if __name__ == '__main__':
    unittest.main(verbosity=2)
