"""合成黑盒测试：只调用 convert()，不联网、不读库、不接触任何真实账单。"""
import json
import subprocess
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import overlay  # noqa: E402

NOW = 1795900000000  # 2026-11-29 前后，任意固定值；下面按北京时间取日
DAY = overlay.beijing_day(NOW)


def usage(account='a1', provider='workbuddy', requests=10, successful=9, tokens=100,
          cost=None, unpriced=0, observed=NOW - 1000):
    return {'requests': requests, 'successful': successful, 'tokens': tokens,
            'costUsd': cost, 'unpricedRequests': unpriced, 'observedAt': observed}


def account(account='a1', provider='workbuddy', **kwargs):
    return {'accountId': account, 'provider': provider, 'usage': usage(account, provider, **kwargs)}


def bill(account='a1', provider='workbuddy', day=DAY, currency='USD', amount=2.5,
         requests=None, tokens=None, observed=NOW - 1000, complete=True, scope='account'):
    return {'accountId': account, 'provider': provider, 'day': day, 'currency': currency,
            'amount': amount, 'requests': requests, 'tokens': tokens,
            'observedAt': observed, 'complete': complete, 'scope': scope}


def snapshot(accounts=None, bills=None, day=DAY, now=NOW, max_age=3600_000):
    return {'day': day, 'now': now, 'maxBillAgeMs': max_age,
            'accounts': [account()] if accounts is None else accounts,
            'bills': [] if bills is None else bills}


class Tests(unittest.TestCase):
    def ok(self, value):
        return overlay.convert(value)

    def bad(self, value, kind=overlay.Invalid):
        with self.assertRaises(kind):
            overlay.convert(value)

    def test_fresh_complete_usd_bill_overlays_today(self):
        out = self.ok(snapshot(bills=[bill(amount=2.5, requests=12, tokens=140)]))
        row = out['rows'][0]
        self.assertEqual((row['source'], row['overlaid'], row['costSource']), ('bill', True, 'bill'))
        self.assertEqual((row['requests'], row['tokens'], row['costUsd']), (12, 140, '2.5'))
        self.assertEqual(out['totals']['billUsd'], '2.5')
        self.assertEqual(out['totals']['estimateUsd'], '0')
        self.assertTrue(out['complete'] and out['today'])

    def test_history_day_never_overlaid(self):
        old = int(overlay.datetime(2026, 11, 1, 12, tzinfo=overlay.BEIJING).timestamp() * 1000)
        out = self.ok(snapshot(accounts=[account(observed=old)],
                               bills=[bill(day='2026-11-01', observed=old)], day='2026-11-01'))
        self.assertFalse(out['today'])
        self.assertFalse(out['rows'][0]['overlaid'])
        self.assertEqual(out['totals']['billUsd'], '0')

    def test_usage_from_other_day_is_not_summed(self):
        out = self.ok(snapshot(accounts=[account(observed=NOW - 86400_000 * 2)]))
        self.assertEqual(out['rows'], [])
        self.assertFalse(out['complete'])
        self.assertEqual(out['warnings'][0]['code'], 'usage-day-mismatch')

    def test_incomplete_or_stale_bill_keeps_reading(self):
        for patch, code in (({'complete': False}, 'bill-incomplete'),
                            ({'observed': NOW - 7200_000}, 'bill-stale'),
                            ({'amount': None}, 'bill-amount-missing')):
            out = self.ok(snapshot(accounts=[account(cost=1.25)], bills=[bill(**patch)]))
            row = out['rows'][0]
            self.assertFalse(row['overlaid'], code)
            self.assertEqual((row['costUsd'], row['costSource']), ('1.25', 'estimate'))
            self.assertIn(code, [w['code'] for w in out['warnings']])
            self.assertFalse(out['complete'])

    def test_future_bill_timestamp_is_rejected(self):
        self.bad(snapshot(bills=[bill(observed=NOW + 1)]))

    def test_duplicate_bill_for_same_account_day_is_rejected(self):
        self.bad(snapshot(bills=[bill(), bill()]))

    def test_model_or_key_scoped_bill_is_rejected(self):
        for key in ('model', 'modelId', 'apiKey', 'apiKeyId'):
            self.bad(snapshot(bills=[dict(bill(), **{key: 'x'})]))
        self.bad(snapshot(bills=[bill(scope='model')]))

    def test_non_usd_bill_is_not_converted(self):
        out = self.ok(snapshot(accounts=[account(cost=3)], bills=[bill(currency='CNY', amount=18)]))
        row = out['rows'][0]
        self.assertFalse(row['overlaid'])
        self.assertEqual((row['costUsd'], row['costSource']), ('3', 'estimate'))
        self.assertEqual([w['code'] for w in out['warnings']], ['currency-not-usd'])

    def test_bill_and_estimate_totals_stay_separate(self):
        accounts = [account('a1', cost=1), account('a2', cost=2)]
        out = self.ok(snapshot(accounts=accounts, bills=[bill('a1', amount=9)]))
        self.assertEqual((out['totals']['billUsd'], out['totals']['estimateUsd']), ('9', '2'))

    def test_unknown_cost_is_counted_not_guessed(self):
        out = self.ok(snapshot(accounts=[account(cost=None)], bills=[]))
        row = out['rows'][0]
        self.assertEqual((row['costUsd'], row['costSource']), (None, 'unknown'))
        self.assertEqual(out['totals']['unknownCostAccounts'], 1)
        self.assertEqual(out['totals']['billUsd'], '0')

    def test_explicit_zero_is_an_estimate_not_missing(self):
        out = self.ok(snapshot(accounts=[account(cost=0)]))
        self.assertEqual((out['rows'][0]['costUsd'], out['rows'][0]['costSource']), ('0', 'estimate'))
        self.assertEqual(out['totals']['unknownCostAccounts'], 0)

    def test_decimal_sum_does_not_drift(self):
        accounts = [account('a1', cost=0.1), account('a2', cost=0.2)]
        out = self.ok(snapshot(accounts=accounts))
        self.assertEqual(out['totals']['estimateUsd'], '0.3')

    def test_bill_without_account_is_a_warning(self):
        out = self.ok(snapshot(bills=[bill('ghost')]))
        self.assertIn('bill-without-account', [w['code'] for w in out['warnings']])
        self.assertFalse(out['complete'])

    def test_rows_are_deterministic(self):
        accounts = [account('b2', 'zz'), account('a1', 'zz'), account('a0', 'aa')]
        out = self.ok(snapshot(accounts=accounts))
        self.assertEqual([(r['provider'], r['accountId']) for r in out['rows']],
                         [('aa', 'a0'), ('zz', 'a1'), ('zz', 'b2')])
        self.assertEqual(self.ok(snapshot(accounts=list(reversed(accounts)))), out)

    def test_structure_and_types_are_strict(self):
        for patch in ({'extra': 1}, {'accounts': {}}, {'accounts': [account(), account()]},
                      {'now': True}, {'maxBillAgeMs': -1}, {'day': '2026-1-1'},
                      {'accounts': [dict(account(), usage=dict(usage(), requests=True))]},
                      {'accounts': [dict(account(), usage=dict(usage(), costUsd='1'))]},
                      {'accounts': [dict(account(), accountId='')]}):
            self.bad(dict(snapshot(), **patch))

    def test_no_echo_of_input_values(self):
        marker = 'SYNTHETIC_PRIVATE_MARKER'
        with self.assertRaises(overlay.Invalid) as caught:
            overlay.convert(dict(snapshot(), accounts=[dict(account(), accountId=marker, extra=marker)]))
        self.assertNotIn(marker, str(caught.exception))

    def test_cli_exit_codes_and_silent_stdout_on_error(self):
        good = subprocess.run([sys.executable, '-I', '-B', str(HERE / 'overlay.py')],
                              input=json.dumps(snapshot()).encode(), capture_output=True, timeout=15)
        self.assertEqual((good.returncode, good.stderr), (0, b''))
        self.assertEqual(json.loads(good.stdout)['rows'][0]['accountId'], 'a1')
        bad = subprocess.run([sys.executable, '-I', '-B', str(HERE / 'overlay.py')],
                             input=b'{"day":1}', capture_output=True, timeout=15)
        self.assertEqual((bad.returncode, bad.stdout), (2, b''))
        self.assertTrue(bad.stderr.strip())

    def test_input_cap_refuses_instead_of_truncating(self):
        raw = b' ' * (4 * 1024 * 1024 + 1)
        p = subprocess.run([sys.executable, '-I', '-B', str(HERE / 'overlay.py')],
                           input=raw, capture_output=True, timeout=15)
        self.assertEqual((p.returncode, p.stdout), (3, b''))


if __name__ == '__main__':
    unittest.main(verbosity=2)