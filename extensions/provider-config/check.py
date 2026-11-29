"""官方 custom provider 建卡参数预检：优先复用官方能力，不写插件。

本工具不创建提供商、不联网、不写配置。它把
`core/custom_providers.rs::create` 的校验规则前置成一份离线 lint，用来回答
“这家上游能不能直接作为官方自定义提供商接入”。输出只含归一化参数、告警和
选型结论；`apiKey` 一律不接受——按官方契约它是账号属性，不是提供商字段。
"""
import json
import re
import sys
import urllib.parse

MAX_INPUT = 1024 * 1024
NAME_CHARS = 64
HEADER_ENTRIES = 16
HEADER_NAME_CHARS = 64
HEADER_VALUE_CHARS = 512
SUFFIX_CHARS = 128
PROTOCOLS = ('chat_completions', 'responses', 'anthropic', 'bedrock', 'vertex')
TOOL_TYPES = ('', 'custom')
EMULATIONS = ('', 'opencode')
BALANCE_SCHEMES = ('sub2api', 'new_api', 'deepseek', 'opencode', 'sensenova', 'zhipu', 'zhipu_zai')
CREATE_KEYS = {'name', 'protocol', 'baseUrl', 'presetKey', 'urlSuffix', 'headers',
               'anthropicToolType', 'clientEmulation', 'balanceScheme'}
LONG_SECRET = re.compile(r'^(sk-|Bearer\s|ghp_|xox[baprs]-)', re.IGNORECASE)


class Invalid(ValueError):
    """参数无效；消息只含字段名，不回显具体值。"""


class Unsupported(ValueError):
    """官方 custom provider 无法表达的协议或形态。"""


def check_name(value):
    name = value.strip() if isinstance(value, str) else ''
    if not name:
        raise Invalid('缺少 name。')
    if len(name) > NAME_CHARS:
        raise Invalid(f'name 超过 {NAME_CHARS} 个字符。')
    return name


def check_protocol(value):
    protocol = value.strip() if isinstance(value, str) else ''
    if protocol in PROTOCOLS:
        return protocol
    if protocol in ('bedrock_converse', 'vertex_gemini'):
        raise Invalid('协议名用 bedrock / vertex；converse、generateContent 是动作而不是协议。')
    raise Invalid('/'.join(PROTOCOLS) + ' 之一。')


def check_base_url(value, warnings):
    raw = value.strip() if isinstance(value, str) else ''
    if not raw:
        raise Invalid('缺少 baseUrl。')
    try:
        parts = urllib.parse.urlsplit(raw)
    except ValueError:
        raise Invalid('baseUrl 不是合法 URL。')
    if parts.scheme not in ('http', 'https'):
        raise Invalid('baseUrl 必须以 http:// 或 https:// 开头。')
    if not parts.hostname or any(ch.isspace() for ch in raw):
        raise Invalid('baseUrl 缺少主机或含空白。')
    try:
        parts.port
    except ValueError:
        raise Invalid('baseUrl 端口无效。')
    if parts.scheme == 'http' and parts.hostname not in ('127.0.0.1', '::1', 'localhost'):
        warnings.append('base-url-not-https')
    if parts.query or parts.fragment or parts.username or parts.password:
        warnings.append('base-url-has-query-or-credentials')
    return raw.rstrip('/')


def check_suffix(value):
    text = value.strip() if isinstance(value, str) else ''
    if not text:
        return ''
    if not text.startswith('?') or any(ch.isspace() for ch in text) or len(text) > SUFFIX_CHARS:
        raise Invalid('urlSuffix 必须是以 ? 开头、无空白、不超过 128 字符的查询串。')
    return text


def check_headers(value, warnings):
    if value is None:
        return {}
    if type(value) is not dict or len(value) > HEADER_ENTRIES:
        raise Invalid(f'headers 必须是不超过 {HEADER_ENTRIES} 条的 JSON 对象。')
    out = {}
    for key, item in value.items():
        name = key.strip()
        text = item.strip() if isinstance(item, str) else ''
        if not name or not text:
            raise Invalid('headers 的头名与值都必须是非空字符串。')
        if ':' in name or any(ch.isspace() for ch in name) or len(name) > HEADER_NAME_CHARS:
            raise Invalid('headers 的头名不合法（含空白、冒号或超长）。')
        if len(text) > HEADER_VALUE_CHARS:
            raise Invalid('headers 的值超过 512 字符。')
        # 预检输出可能被贴进工单或日志：疑似凭据一律脱敏，只保留告警。
        if name.lower() in ('authorization', 'x-api-key', 'api-key'):
            warnings.append('authorization-belongs-to-account')
            out[name] = '<redacted>'
        elif LONG_SECRET.match(text):
            warnings.append('credential-like-header-value')
            out[name] = '<redacted>'
        else:
            out[name] = text
    return out


def check_enum(value, allowed, field):
    text = value.strip() if isinstance(value, str) else ''
    if not text:
        return ''
    if text.lower() not in allowed:
        raise Invalid(f'{field} 只能是 {allowed} 之一。')
    return text.lower()


def check(payload):
    if type(payload) is not dict or set(payload) - CREATE_KEYS:
        raise Invalid('建卡参数含未知字段；apiKey 属于账号，不写进提供商。')
    warnings = []
    normalized = {
        'name': check_name(payload.get('name')),
        'protocol': check_protocol(payload.get('protocol')),
        'baseUrl': check_base_url(payload.get('baseUrl'), warnings),
        'urlSuffix': check_suffix(payload.get('urlSuffix')),
        'headers': check_headers(payload.get('headers'), warnings),
        'anthropicToolType': check_enum(payload.get('anthropicToolType'), TOOL_TYPES, 'anthropicToolType'),
        'clientEmulation': check_enum(payload.get('clientEmulation'), EMULATIONS, 'clientEmulation'),
        'balanceScheme': check_enum(payload.get('balanceScheme'), BALANCE_SCHEMES, 'balanceScheme'),
    }
    return {
        'ok': True,
        'recommendation': 'custom-provider',
        'normalized': normalized,
        'warnings': sorted(set(warnings)),
        'note': '协议三选一即可接入；认证放在账号 apiKey，不写入提供商记录。',
    }


def main(argv):
    usage = 'python -I -B check.py  从标准输入读取建卡 JSON。'
    if argv == ['--help']:
        sys.stderr.buffer.write((usage + '\n').encode('utf-8'))
        return 0
    if argv:
        sys.stderr.buffer.write((usage + '\n').encode('utf-8'))
        return 2
    try:
        raw = sys.stdin.buffer.read(MAX_INPUT + 1)
        if len(raw) > MAX_INPUT:
            raise Unsupported('输入超过 1 MiB 限额。')
        result = check(json.loads(raw.decode('utf-8-sig')))
        out = json.dumps(result, ensure_ascii=False, indent=2).encode('utf-8') + b'\n'
    except Unsupported as exc:
        sys.stderr.buffer.write(f'不支持：{exc}\n'.encode('utf-8'))
        return 3
    except Invalid as exc:
        sys.stderr.buffer.write(f'输入错误：{exc}\n'.encode('utf-8'))
        return 2
    except (ValueError, RecursionError, OSError):
        sys.stderr.buffer.write('输入错误：需要有效的 UTF-8 JSON；不回显输入内容。\n'.encode('utf-8'))
        return 2
    sys.stdout.buffer.write(out)
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))