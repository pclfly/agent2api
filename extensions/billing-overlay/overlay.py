"""账户账单与当日用量读数的对账判定（纯函数，不联网、不读库、不写文件）。

输入是两份已经取好的快照：账号用量读数（来自受保护 stats/usage 接口）与账单行
（来自各 provider 账单适配器，本工具不实现取数）。输出是逐账号的合并结果与
分源合计，只回答“这条账单能不能覆盖今天这场读数”，不做模型/API Key 分摊。

沿用本地 1708c93f 的边界：只在账单属于同一北京自然日、标记完整、读取新鲜、
明确为账户级且币种为 USD 时才覆盖；其余情况一律保留原读数并降级标注，绝不
把部分账号或部分账单写成全量，也不把估算值混进实报合计。
"""
import json
import re
import sys
from datetime import datetime, timedelta, timezone
from decimal import Decimal

MAX_INPUT = 4 * 1024 * 1024
MAX_ACCOUNTS = 2000
MAX_BILLS = 2000
MAX_WARNINGS = 2000
BEIJING = timezone(timedelta(hours=8))
DAY = re.compile(r'^\d{4}-\d{2}-\d{2}$')
DIVISIBLE_KEYS = ('model', 'modelId', 'apiKey', 'apiKeyId', 'api_key', 'api_key_id')


class Invalid(ValueError):
    """输入结构或取值无效；错误消息只含固定字段名与序号。"""


class Unsupported(ValueError):
    """超出本工具的输入范围，必须整份拒绝而不是截断。"""


def obj(value, required, where):
    if type(value) is not dict or set(value) != set(required):
        raise Invalid(f'{where} 字段缺失、未知或不是对象。')
    return value


def text(value, where, limit=200):
    if not isinstance(value, str) or not value or len(value) > limit:
        raise Invalid(f'{where} 必须是非空字符串且不超过 {limit} 字符。')
    if any(ord(ch) < 32 or ord(ch) == 127 for ch in value):
        raise Invalid(f'{where} 不得包含控制字符。')
    return value


def integer(value, where, minimum=0):
    if type(value) is not int or value < minimum:
        raise Invalid(f'{where} 必须是不小于 {minimum} 的整数。')
    return value


def money(value, where):
    if value is None:
        return None
    if type(value) not in (int, float) or not (isinstance(value, int) or value == value):
        raise Invalid(f'{where} 必须是有限数字或 null。')
    number = Decimal(str(value))
    if not number.is_finite() or number < 0:
        raise Invalid(f'{where} 必须是非负有限数字或 null。')
    return number


def beijing_day(ms):
    return datetime.fromtimestamp(ms / 1000, BEIJING).date().isoformat()


def decimal_text(value):
    if value is None:
        return None
    text = format(value.normalize(), 'f')
    return text if text else '0'


def warning(rows, code, account_id):
    if len(rows) < MAX_WARNINGS:
        rows.append({'code': code, 'accountId': account_id})


def parse_account(entry, where):
    obj(entry, ('accountId', 'provider', 'usage'), where)
    usage = obj(entry['usage'], ('requests', 'successful', 'tokens', 'costUsd',
                                 'unpricedRequests', 'observedAt'), f'{where} 用量')
    return {
        'accountId': text(entry['accountId'], f'{where} accountId', 128),
        'provider': text(entry['provider'], f'{where} provider', 128),
        'requests': integer(usage['requests'], f'{where} requests'),
        'successful': integer(usage['successful'], f'{where} successful'),
        'tokens': integer(usage['tokens'], f'{where} tokens'),
        'costUsd': money(usage['costUsd'], f'{where} costUsd'),
        'unpricedRequests': integer(usage['unpricedRequests'], f'{where} unpricedRequests'),
        'observedAt': integer(usage['observedAt'], f'{where} observedAt'),
    }


def parse_bill(entry, where):
    scope = entry.get('scope') if isinstance(entry, dict) else None
    for key in DIVISIBLE_KEYS:
        if isinstance(entry, dict) and key in entry:
            raise Invalid(f'{where} 含 {key}：账单不得分摊到模型或 API Key。')
    if scope != 'account':
        raise Invalid(f'{where} scope 必须是 account；本工具不处理更细粒度的账单。')
    obj(entry, ('accountId', 'provider', 'day', 'currency', 'amount', 'requests',
                'tokens', 'observedAt', 'complete', 'scope'), where)
    if not DAY.match(entry['day']):
        raise Invalid(f'{where} day 必须是 YYYY-MM-DD。')
    if type(entry['complete']) is not bool:
        raise Invalid(f'{where} complete 必须是布尔值。')
    return {
        'accountId': text(entry['accountId'], f'{where} accountId', 128),
        'provider': text(entry['provider'], f'{where} provider', 128),
        'day': entry['day'],
        'currency': text(entry['currency'], f'{where} currency', 16),
        'amount': money(entry['amount'], f'{where} amount'),
        'requests': None if entry['requests'] is None else integer(entry['requests'], f'{where} requests'),
        'tokens': None if entry['tokens'] is None else integer(entry['tokens'], f'{where} tokens'),
        'observedAt': integer(entry['observedAt'], f'{where} observedAt'),
        'complete': entry['complete'],
    }


def convert(snapshot):
    obj(snapshot, ('day', 'now', 'maxBillAgeMs', 'accounts', 'bills'), '输入')
    if not isinstance(snapshot['day'], str) or not DAY.match(snapshot['day']):
        raise Invalid('day 必须是 YYYY-MM-DD。')
    now = integer(snapshot['now'], 'now')
    max_age = integer(snapshot['maxBillAgeMs'], 'maxBillAgeMs')
    accounts, bills = snapshot['accounts'], snapshot['bills']
    if type(accounts) is not list or type(bills) is not list:
        raise Invalid('accounts 与 bills 必须是数组。')
    if len(accounts) > MAX_ACCOUNTS or len(bills) > MAX_BILLS:
        raise Unsupported('超过本工具的账号或账单条数上限；不截断。')

    parsed_accounts = [parse_account(item, f'账号 #{i}') for i, item in enumerate(accounts, 1)]
    parsed_bills = [parse_bill(item, f'账单 #{i}') for i, item in enumerate(bills, 1)]
    seen_accounts = set()
    for account in parsed_accounts:
        key = account['accountId']
        if key in seen_accounts:
            raise Invalid('账号列表出现重复 accountId；合并会掩盖冲突。')
        seen_accounts.add(key)
    seen_bills = set()
    for bill in parsed_bills:
        key = (bill['accountId'], bill['day'])
        if key in seen_bills:
            raise Invalid('同一账号同一天出现多条账单；不猜测哪条为准。')
        seen_bills.add(key)

    today = beijing_day(now)
    day = snapshot['day']
    same_day = today == day
    # 覆盖只对“今天”这场读数有意义；历史日快照一律保留原读数。
    by_account = ({bill['accountId']: bill for bill in parsed_bills if bill['day'] == day}
                  if same_day else {})
    warnings = []
    if not same_day:
        warning(warnings, 'not-today', '')

    rows = []
    totals = {'requests': 0, 'successful': 0, 'tokens': 0,
              'billUsd': Decimal(0), 'estimateUsd': Decimal(0),
              'unknownCostAccounts': 0, 'unpricedRequests': 0}
    complete = same_day
    for account in parsed_accounts:
        account_id = account['accountId']
        notes = []
        if beijing_day(account['observedAt']) != day:
            warning(warnings, 'usage-day-mismatch', account_id)
            notes.append('usage-day-mismatch')
            complete = False
            continue
        bill = by_account.pop(account_id, None)
        requests = account['requests']
        tokens = account['tokens']
        cost, source = account['costUsd'], ('estimate' if account['costUsd'] is not None else 'unknown')
        overlaid = False
        if bill is None:
            pass
        elif bill['currency'] != 'USD':
            warning(warnings, 'currency-not-usd', account_id)
            notes.append('currency-not-usd')
        elif not bill['complete']:
            warning(warnings, 'bill-incomplete', account_id)
            notes.append('bill-incomplete')
        elif bill['amount'] is None:
            warning(warnings, 'bill-amount-missing', account_id)
            notes.append('bill-amount-missing')
        elif bill['observedAt'] > now:
            raise Invalid('账单 observedAt 晚于 now；时钟不一致时不覆盖。')
        elif now - bill['observedAt'] > max_age:
            warning(warnings, 'bill-stale', account_id)
            notes.append('bill-stale')
        else:
            overlaid = True
            cost, source = bill['amount'], 'bill'
            requests = bill['requests'] if bill['requests'] is not None else requests
            tokens = bill['tokens'] if bill['tokens'] is not None else tokens
        row = {'accountId': account_id, 'provider': account['provider'],
               'source': 'bill' if overlaid else 'usage', 'overlaid': overlaid,
               'requests': requests, 'successful': account['successful'], 'tokens': tokens,
               'costUsd': decimal_text(cost), 'costSource': source,
               'warnings': notes}
        rows.append(row)
        totals['requests'] += requests
        totals['successful'] += account['successful']
        totals['tokens'] += tokens
        totals['unpricedRequests'] += account['unpricedRequests']
        if source == 'bill':
            totals['billUsd'] += cost
        elif source == 'estimate':
            totals['estimateUsd'] += cost
        else:
            totals['unknownCostAccounts'] += 1
    for orphan in sorted(by_account):
        warning(warnings, 'bill-without-account', orphan)
        complete = False
    if any(note for row in rows for note in row['warnings']):
        complete = False
    rows.sort(key=lambda row: (row['provider'], row['accountId']))
    return {
        'day': day, 'today': same_day, 'complete': complete,
        'rows': rows, 'warnings': warnings,
        'totals': {**totals, 'billUsd': decimal_text(totals['billUsd']),
                   'estimateUsd': decimal_text(totals['estimateUsd'])},
    }


def diagnostic(message):
    sys.stderr.buffer.write((message + '\n').encode('utf-8'))


def main(argv):
    usage = 'python -I -B overlay.py  从标准输入读取 UTF-8 JSON 快照。'
    if argv == ['--help']:
        diagnostic(usage)
        return 0
    if argv:
        diagnostic(usage)
        return 2
    try:
        raw = sys.stdin.buffer.read(MAX_INPUT + 1)
        if len(raw) > MAX_INPUT:
            raise Unsupported('输入超过 4 MiB 限额；不截断。')
        snapshot = json.loads(raw.decode('utf-8-sig'))
        result = convert(snapshot)
        out = json.dumps(result, ensure_ascii=False, indent=2).encode('utf-8') + b'\n'
    except Unsupported as exc:
        diagnostic(f'拒绝处理：{exc}')
        return 3
    except Invalid as exc:
        diagnostic(f'输入错误：{exc}')
        return 2
    except (ValueError, RecursionError, OSError):
        diagnostic('输入错误：需要有效的 UTF-8 JSON；不回显输入内容。')
        return 2
    sys.stdout.buffer.write(out)
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))