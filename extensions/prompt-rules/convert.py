"""旧 /api/prompt 读取快照 → 官方 /api/prompt/rules 保存 JSON（只转换，不发送）。"""
import hashlib
import json
import re
import sys

MAX_INPUT = 4 * 1024 * 1024  # 工具自身限额
MAX_TEXT = 1024 * 1024
MAX_RULES = 200
# 固定 1708c93f / c176df7c 的 BUILT_IN_PROMPT UTF-8 SHA-256。
BUILTIN_SHA256 = 'd388b61d0b7b466e03739eb6a7f699caa4c99e6eda13dc5bb33218f3681c2c23'
# Rust str::trim() 使用 Unicode White_Space；Python 默认 strip() 还会删 U+001C..001F。
RUST_SPACE = '\t\n\v\f\r \x85\xa0\u1680' + ''.join(map(chr, range(0x2000, 0x200b))) + '\u2028\u2029\u202f\u205f\u3000'
CONTENT = {'promptMode', 'promptFile', 'promptText', 'promptSource', 'promptFileError'}
SNAPSHOT_META = {'promptLines', 'degradeActive', 'degradeUntil', 'degradeUntilText', 'promptProviderOptions', 'promptGateway', 'promptGatewayText'}


class Invalid(ValueError):
    """无效输入；错误消息只用固定字段名或序号。"""


class Unsupported(ValueError):
    """不在可保真的子集内，必须整份拒绝。"""


def fields(obj, required, optional, where):
    if type(obj) is not dict or not required <= obj.keys() or obj.keys() - required - optional:
        raise Invalid(f'{where} 字段缺失、未知或不是对象；需要旧 GET 快照，不是 PUT 补丁。')


def unique_pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise Invalid('JSON 出现重复键。')
        result[key] = value
    return result


def invalid_constant(_):
    raise Invalid('JSON 不接受非有限数字。')


def content(obj, where, *, fallback=False):
    mode, source = obj['promptMode'], obj['promptSource']
    text, file, error = obj['promptText'], obj['promptFile'], obj['promptFileError']
    if mode not in ('passthrough', 'custom', 'append') or source not in ('none', 'inline', 'builtin', 'file'):
        raise Invalid(f'{where} 的模式或来源不是旧 GET 的规范值。')
    if not isinstance(text, str) or not isinstance(file, str) or (error is not None and not isinstance(error, str)):
        raise Invalid(f'{where} 的正文、文件或错误类型无效。')
    if file or error is not None or source == 'file':
        raise Unsupported(f'{where} 含文件路径、文件错误或文件来源；工具不会读取该文件。')
    builtin = source == 'builtin'
    if builtin and (mode not in ('custom', 'append') or hashlib.sha256(text.encode('utf-8')).hexdigest() != BUILTIN_SHA256):
        raise Unsupported(f'{where} 的内置来源不等于固定版本内置正文。')
    if (mode == 'passthrough') != (source == 'none'):
        raise Invalid(f'{where} 的模式和来源矛盾。')
    trimmed = text.strip(RUST_SPACE)
    if (not trimmed and (text or source == 'inline')) or (fallback and trimmed != text):
        raise Invalid(f'{where} 的正文与该 GET 的归一语义不符。')
    if 'promptLines' in obj:
        lines = text.count('\n') + int(bool(text) and not text.endswith('\n'))  # Rust str::lines()
        if type(obj['promptLines']) is not int or obj['promptLines'] != lines:
            raise Invalid(f'{where} 的 promptLines 与正文不一致。')
    if len(text.encode('utf-8')) > MAX_TEXT:
        raise Unsupported(f'{where} 超过官方每份正文 1 MiB 上限。')
    if builtin:
        # Content.text 留空会在固定版本的 resolve_choice 中重新选用相同内置正文。
        text = ''
    return {'mode': mode, 'file': '', 'text': text}


def convert(snapshot):
    if type(snapshot) is dict and ('success' in snapshot or 'data' in snapshot):
        fields(snapshot, {'success', 'data'}, set(), '响应信封')
        if snapshot['success'] is not True:
            raise Invalid('仅接受成功响应。')
        snapshot = snapshot['data']
    fields(snapshot, CONTENT | {'promptProviders'} | SNAPSHOT_META, set(), '全局')
    if type(snapshot['degradeActive']) is not bool or type(snapshot['degradeUntil']) is not int \
            or not isinstance(snapshot['degradeUntilText'], str) or type(snapshot['promptProviderOptions']) is not list:
        raise Invalid('降级状态或 promptProviderOptions 类型不正确。')
    for field in ('promptGateway', 'promptGatewayText'):
        table = snapshot.get(field, {})
        if type(table) is not dict:
            raise Invalid(f'{field} 必须是对象。')
        if table:
            raise Unsupported('网关自带提示词是独立设置；不把含这些覆盖的快照当成完整迁移。')
    fallback = content(snapshot, '全局', fallback=True)
    providers = snapshot['promptProviders']
    if type(providers) is not dict:
        raise Invalid('promptProviders 必须是完整对象；null 不是快照。')
    groups = {}
    for i, (pid, entry) in enumerate(providers.items(), 1):
        where = f'提供商条目 #{i}'
        if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]{0,127}', pid):
            raise Unsupported(f'{where} 的 ID 不在支持范围内。')
        fields(entry, CONTENT | {'promptModels', 'promptLines'}, set(), where)
        scope = entry['promptModels']
        if scope is not None:
            if type(scope) is not list or len(scope) > 10_000 or any(
                not isinstance(s, str) or not 1 <= len(s.strip(RUST_SPACE)) <= 2048 for s in scope
            ):
                raise Invalid(f'{where} 的 promptModels 无效。')
            # 未命中的旧模型返回 None；官方动作没有能在普通及降级状态下都等于 None 的选项。
            raise Unsupported(f'{where} 的 promptModels 是数组；官方规则无法表达范围未命中时的绝对不处理。')
        choice = content(entry, where)
        folded = pid.lower()  # ID 已限 ASCII
        count, previous = groups.get(folded, (0, choice))
        if choice != previous:
            raise Unsupported(f'{where} 的大小写变体有不同设置，官方 provider:is 无法区分。')
        groups[folded] = (count + 1, choice)
    if len(groups) > MAX_RULES:
        raise Unsupported('超过官方 200 条规则上限，不截断。')
    rules = []
    for i, (pid, (count, choice)) in enumerate(sorted(groups.items()), 1):
        # 旧表精确查找，新规则比较 ASCII 大小写等价类；脚本插件可使用大写 ID。
        # k 个 ASCII 字母产生 2**k 种拼法。重复 JSON 键已拒绝，验证数量即可。
        if count != 2 ** sum('a' <= c <= 'z' for c in pid):
            raise Unsupported('提供商 ID 缺少大小写变体；直接转换会扩大旧覆盖的范围。')
        rules.append({
            'id': f'legacy-provider-{i}', 'name': f'提供商 {pid[:72]}', 'enabled': True, 'logic': 'all',
            'conditions': [{'id': f'p-{i}', 'field': 'provider', 'op': 'is', 'values': [pid]}], **choice,
        })
    return {'rules': rules, 'fallback': fallback}


def diagnostic(message):
    sys.stderr.buffer.write((message + '\n').encode('utf-8'))


def main(argv):
    usage = 'python -I -B convert.py --revision <64位小写十六进制>  从标准输入读取 UTF-8 JSON。'
    if argv == ['--help']:
        diagnostic(usage)
        return 0
    if len(argv) != 2 or argv[0] != '--revision' or not re.fullmatch('[0-9a-f]{64}', argv[1]):
        diagnostic(usage)
        return 2
    try:
        raw = sys.stdin.buffer.read(MAX_INPUT + 1)
        if len(raw) > MAX_INPUT:
            raise Unsupported('输入超过工具的 4 MiB 限额；不截断。')
        obj = json.loads(raw.decode('utf-8-sig'), object_pairs_hook=unique_pairs, parse_constant=invalid_constant)
        # Python 默认保留转义中的孤立代理项，serde_json 不接受；也拒绝溢出为 inf 的数字。
        json.dumps(obj, ensure_ascii=False, allow_nan=False).encode('utf-8')
        result = {'config': convert(obj), 'revision': argv[1]}
        encoded = json.dumps(result, ensure_ascii=False, indent=2).encode('utf-8') + b'\n'
    except Unsupported as exc:
        diagnostic(f'拒绝转换：{exc}')
        return 3
    except Invalid as exc:
        diagnostic(f'输入错误：{exc}')
        return 2
    except (ValueError, RecursionError, OSError):
        diagnostic('输入错误：需要有效的 UTF-8 JSON；不回显输入内容。')
        return 2
    sys.stdout.buffer.write(encoded)  # 全部校验完毕才写；不打开任何配置路径、数据库或网络连接。
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
