"""订阅控制面：拉取订阅正文、产出脱敏节点清单、校验内核工件（不注入转发）。

刻意只做控制面：写入的清单是给宿主接缝或人工核对用的数据，本工具不修改
Server 配置、不启动内核、不把节点塞进 `/v1` 转发路径。原始 URI（含密码/UUID）
默认不落盘，只有显式 `--store-raw` 才写 0600 文件；标准输出永远不含凭据。

协议解析采取失败即拒绝：只认能确定结构并取出 host/port/凭据的 ss、vmess、
trojan、vless 写法，其余整行跳过并计数，不猜测、不兼容模糊格式。
"""
import argparse
import base64
import hashlib
import json
import os
import re
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request

MAX_BODY = 4 * 1024 * 1024
MAX_NODES = 1000
MAX_NAME = 120
MAX_ARTIFACT = 256 * 1024 * 1024
TIMEOUT = 15
REDIRECTS = 3
SCHEMES = ('ss', 'vmess', 'trojan', 'vless', 'http', 'https', 'socks5', 'socks5h')
LOOPBACK = ('127.0.0.1', '::1', 'localhost')
HEX64 = re.compile(r'^[0-9a-f]{64}$')
BAD_HOST = set('<>"\\/|?#@ \t\r\n')


class Invalid(ValueError):
    """输入无效；错误消息只含固定字段名或序号。"""


class Unsupported(ValueError):
    """超出范围或不允许的操作，整份拒绝而不是降级。"""


def decode64(text):
    compact = text.strip().replace('-', '+').replace('_', '/')
    compact += '=' * (-len(compact) % 4)
    try:
        return base64.b64decode(compact, validate=True)
    except (ValueError, base64.binascii.Error):
        raise Invalid('订阅正文不是有效 base64。')


def split_name(rest):
    if '#' in rest:
        rest, name = rest.split('#', 1)
        name = urllib.parse.unquote(name)
    else:
        name = ''
    return rest, ''.join(ch for ch in name if ord(ch) >= 32 and ord(ch) != 127)[:MAX_NAME]


def split_query(rest):
    return rest.split('?', 1)[0] if '?' in rest else rest


def check_host(host, where):
    if not host or len(host) > 255 or BAD_HOST & set(host) or any(ord(ch) < 32 for ch in host):
        raise Invalid(f'{where} 的主机名无效。')
    return host


def check_port(value, where):
    text = str(value)
    if not text.isdigit() or not 1 <= int(text) <= 65535:
        raise Invalid(f'{where} 的端口无效。')
    return int(text)


def split_hostport(value, where):
    value = value.strip().strip('/')
    if value.startswith('['):
        end = value.find(']')
        if end < 0 or not value[end + 1:].startswith(':'):
            raise Invalid(f'{where} 的 IPv6 端点无效。')
        return check_host(value[:end + 1], where), check_port(value[end + 2:], where)
    host, _, port = value.rpartition(':')
    if not host:
        raise Invalid(f'{where} 缺少主机名。')
    return check_host(host, where), check_port(port, where)


def parse_ss(rest, where):
    rest, name = split_name(rest)
    rest = split_query(rest)
    if '@' in rest:
        userinfo, hostport = rest.rsplit('@', 1)
        credential = decode64(userinfo).decode('utf-8', 'strict')
    else:
        plain = decode64(rest).decode('utf-8', 'strict')
        if '@' not in plain:
            raise Invalid(f'{where} 的 ss 链接缺少凭据。')
        credential, hostport = plain.rsplit('@', 1)
    if ':' not in credential:
        raise Invalid(f'{where} 的 ss 凭据不是 method:password。')
    host, port = split_hostport(hostport, where)
    return host, port, credential, name


def parse_vmess(rest, where):
    rest, name = split_name(rest)
    try:
        data = json.loads(decode64(split_query(rest)).decode('utf-8', 'strict'))
    except (ValueError, UnicodeDecodeError):
        raise Invalid(f'{where} 的 vmess 载荷不是有效 JSON。')
    if type(data) is not dict:
        raise Invalid(f'{where} 的 vmess 载荷不是对象。')
    host = check_host(str(data.get('add', '')), where)
    port = check_port(data.get('port'), where)
    credential = data.get('id')
    if not isinstance(credential, str) or not credential:
        raise Invalid(f'{where} 的 vmess 缺少 id。')
    label = data.get('ps')
    name = (label if isinstance(label, str) else '') or name
    name = ''.join(ch for ch in name if ord(ch) >= 32 and ord(ch) != 127)[:MAX_NAME]
    return host, port, credential, name


def parse_url_like(scheme, rest, where):
    rest, name = split_name(rest)
    parts = urllib.parse.urlsplit(f'{scheme}://{rest}')
    try:
        port = parts.port
    except ValueError:
        raise Invalid(f'{where} 的 {scheme} 端口无效。')
    if not parts.hostname or not port:
        raise Invalid(f'{where} 的 {scheme} 端点缺少主机或端口。')
    username = urllib.parse.unquote(parts.username or '')
    password = urllib.parse.unquote(parts.password or '')
    credential = username if not password else f'{username}:{password}'
    if scheme in ('http', 'https', 'socks5', 'socks5h'):
        if not username and not password:
            credential = ''
        return check_host(parts.hostname, where), check_port(port, where), credential, name, username, password
    if not credential:
        raise Invalid(f'{where} 的 {scheme} 链接缺少凭据。')
    return check_host(parts.hostname, where), check_port(port, where), credential, name, username, password


def make_node(scheme, host, port, credential, name, username='', password=''):
    digest = hashlib.sha256(f'{scheme}\0{credential}'.encode('utf-8')).hexdigest()
    node_id = hashlib.sha256(f'{scheme}\0{host}\0{port}\0{digest}'.encode('utf-8')).hexdigest()[:16]
    return {'id': node_id, 'scheme': scheme, 'host': host, 'port': port,
            'name': name or f'{scheme}-{host}:{port}', 'credentialSha256': digest,
            '_username': username, '_password': password}


def parse_line(line, where):
    scheme, sep, rest = line.partition('://')
    if not sep or scheme not in SCHEMES:
        raise Invalid(f'{where} 不是受支持的节点链接。')
    username = password = ''
    if scheme == 'ss':
        host, port, credential, name = parse_ss(rest, where)
        if ':' in credential:
            username, password = credential.split(':', 1)
    elif scheme == 'vmess':
        host, port, credential, name = parse_vmess(rest, where)
    else:
        host, port, credential, name, username, password = parse_url_like(scheme, rest, where)
    digest = hashlib.sha256(f'{scheme}\0{credential}'.encode('utf-8')).hexdigest()
    node_id = hashlib.sha256(f'{scheme}\0{host}\0{port}\0{digest}'.encode('utf-8')).hexdigest()[:16]
    return {'id': node_id, 'scheme': scheme, 'host': host, 'port': port,
            'name': name or f'{scheme}-{host}:{port}', 'credentialSha256': digest,
            '_username': username, '_password': password}


def body_lines(body):
    """订阅正文可能是明文行，也可能是整段 base64；两种都先解成 UTF-8 文本行。"""
    try:
        text = body.decode('utf-8-sig')
    except UnicodeDecodeError:
        raise Unsupported('订阅正文不是 UTF-8；不猜测编码。')
    lines = [line.strip() for line in text.splitlines()]
    lines = [line for line in lines if line and not line.startswith('#')]
    if not lines:
        raise Unsupported('订阅正文没有节点行；不拿空结果覆盖现有清单。')
    if all('://' in line for line in lines):
        return lines
    try:
        inner = decode64(''.join(text.split())).decode('utf-8', 'strict')
    except (Invalid, UnicodeDecodeError):
        raise Unsupported('订阅正文既不是明文节点列表，也不是可解的 base64 列表。')
    lines = [line.strip() for line in inner.splitlines()]
    lines = [line for line in lines if line and not line.startswith('#')]
    if not lines:
        raise Unsupported('订阅正文没有节点行；不拿空结果覆盖现有清单。')
    return lines


def _yaml_scalar(raw):
    value = raw.strip()
    if not value:
        return ''
    if value[0] == '"' and value.endswith('"'):
        try:
            return json.loads(value)
        except ValueError:
            return value[1:-1]
    if value[0] == "'" and value.endswith("'"):
        return value[1:-1].replace("''", "'")
    value = re.sub(r'\s+#.*$', '', value).strip()
    if value in ('true', 'True'):
        return True
    if value in ('false', 'False'):
        return False
    return value


def _yaml_flow(text):
    inner = text.strip()[1:-1]
    fields, part, quote = {}, '', ''
    for ch in inner:
        if quote:
            part += ch
            if ch == quote:
                quote = ''
        elif ch in ('"', "'"):
            quote = ch
            part += ch
        elif ch == ',':
            fields.update(_yaml_pair(part))
            part = ''
        else:
            part += ch
    if part.strip():
        fields.update(_yaml_pair(part))
    return fields


def _yaml_pair(text):
    if ':' not in text:
        return {}
    key, value = text.split(':', 1)
    return {key.strip(): _yaml_scalar(value)}


def _clash_block(text):
    """取出顶层 `proxies:` 块；没有则返回 None。不依赖 PyYAML。"""
    lines = text.splitlines()
    start = None
    for index, line in enumerate(lines):
        match = re.match(r'^proxies:\s*(.*)$', line)
        if match and (not match.group(1).strip() or match.group(1).lstrip().startswith('#')):
            start = index + 1
            break
        if match and match.group(1).strip() == '[]':
            return []
    if start is None:
        return None
    items, current = [], None
    for line in lines[start:]:
        if not line.strip() or line.lstrip().startswith('#'):
            continue
        indent = len(line) - len(line.lstrip())
        stripped = line.strip()
        if indent == 0 and not stripped.startswith('-'):
            break
        if stripped.startswith('-'):
            if current is not None:
                items.append(current)
            rest = stripped[1:].strip()
            current = {}
            if rest.startswith('{') and rest.endswith('}'):
                current = _yaml_flow(rest)
            elif ':' in rest:
                current.update(_yaml_pair(rest))
        elif current is not None and ':' in stripped:
            key, value = stripped.split(':', 1)
            if value.strip():
                current[key.strip()] = _yaml_scalar(value)
    if current is not None:
        items.append(current)
    return items


def _clash_node(proxy, where):
    ptype = str(proxy.get('type', '')).strip().lower()
    server = check_host(str(proxy.get('server', '')).strip(), where)
    port = check_port(proxy.get('port', ''), where)
    name = ''.join(ch for ch in str(proxy.get('name', '')) if ord(ch) >= 32 and ord(ch) != 127)[:MAX_NAME]
    username = str(proxy.get('username', '') or '')
    password = str(proxy.get('password', '') or '')
    if ptype in ('http', 'https'):
        credential = f'{username}:{password}' if password else username
        return make_node(ptype, server, port, credential, name, username, password)
    if ptype in ('socks5', 'socks5h'):
        credential = f'{username}:{password}' if password else username
        return make_node(ptype, server, port, credential, name, username, password)
    if ptype == 'ss':
        cipher = str(proxy.get('cipher', '') or '')
        if not cipher or not password:
            raise Invalid(f'{where} 的 ss 缺少 cipher/password。')
        return make_node('ss', server, port, f'{cipher}:{password}', name)
    if ptype == 'vmess':
        uuid = str(proxy.get('uuid', '') or '')
        if not uuid:
            raise Invalid(f'{where} 的 vmess 缺少 uuid。')
        return make_node('vmess', server, port, uuid, name)
    if ptype == 'trojan':
        if not password:
            raise Invalid(f'{where} 的 trojan 缺少 password。')
        return make_node('trojan', server, port, password, name)
    if ptype == 'vless':
        uuid = str(proxy.get('uuid', '') or '')
        if not uuid:
            raise Invalid(f'{where} 的 vless 缺少 uuid。')
        return make_node('vless', server, port, uuid, name)
    raise Invalid(f'{where} 的 Clash 类型 {ptype or "未知"} 不支持。')


def _analyze_clash(text):
    proxies = _clash_block(text)
    if proxies is None:
        return None
    if not proxies:
        raise Unsupported('Clash 配置里没有 proxies 节点。')
    if len(proxies) > MAX_NODES:
        raise Unsupported('节点数超过上限；不截断。')
    nodes, skipped, seen = [], 0, set()
    for index, proxy in enumerate(proxies, 1):
        try:
            node = _clash_node(proxy, f'第 {index} 个代理')
        except Invalid:
            skipped += 1
            continue
        if node['id'] in seen:
            continue
        seen.add(node['id'])
        nodes.append(node)
    nodes.sort(key=lambda node: (node['scheme'], node['host'], node['port'], node['id']))
    return {'nodes': nodes,
            'counts': {'parsed': len(nodes), 'skipped': skipped,
                       'duplicates': len(proxies) - skipped - len(nodes)},
            'skippedLines': []}


def _decode_text(body):
    try:
        return body.decode('utf-8-sig')
    except UnicodeDecodeError:
        raise Unsupported('订阅正文不是 UTF-8；不猜测编码。')


def analyze(body):
    text = _decode_text(body)
    clash = _analyze_clash(text)
    if clash is not None:
        return clash, []
    lines = [line.strip() for line in text.splitlines()
             if line.strip() and not line.lstrip().startswith('#')]
    if not lines or not all('://' in line for line in lines):
        try:
            inner = decode64(''.join(text.split())).decode('utf-8', 'strict')
        except (Invalid, UnicodeDecodeError):
            raise Unsupported('订阅正文既不是节点列表，也不是可解的 base64，也不是 Clash 配置。')
        clash = _analyze_clash(inner)
        if clash is not None:
            return clash, []
        lines = [line.strip() for line in inner.splitlines()
                 if line.strip() and not line.lstrip().startswith('#')]
        if not lines:
            raise Unsupported('订阅正文没有节点行；不拿空结果覆盖现有清单。')
    if len(lines) > MAX_NODES:
        raise Unsupported('节点数超过上限；不截断。')
    nodes, skipped, seen = [], [], set()
    for index, line in enumerate(lines, 1):
        try:
            node = parse_line(line, f'第 {index} 行')
        except Invalid:
            skipped.append(index)
            continue
        if node['id'] in seen:
            continue
        seen.add(node['id'])
        nodes.append(node)
    nodes.sort(key=lambda node: (node['scheme'], node['host'], node['port'], node['id']))
    result = {'nodes': nodes,
              'counts': {'parsed': len(nodes), 'skipped': len(skipped),
                         'duplicates': len(lines) - len(skipped) - len(nodes)},
              'skippedLines': skipped}
    return result, lines


def parse_subscription(body):
    return public_result(analyze(body)[0])


def origin(url):
    parts = urllib.parse.urlsplit(url)
    return parts.scheme, parts.hostname, parts.port or (443 if parts.scheme == 'https' else 80)


class Redirects(urllib.request.HTTPRedirectHandler):
    max_redirections = REDIRECTS

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if origin(req.full_url) != origin(urllib.parse.urljoin(req.full_url, newurl)):
            raise Unsupported('订阅地址发生跨源重定向；拒绝跟随。')
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def check_url(url, allow_hosts, allow_local_http):
    try:
        parts = urllib.parse.urlsplit(url)
        port = parts.port
    except ValueError:
        raise Invalid('订阅地址不是合法 URL。')
    # 允许查询串与片段：机场订阅链接普遍带 ?token=…；只拒 user:pass@ 内嵌凭据
    if parts.username or parts.password:
        raise Invalid('订阅地址不得内嵌账号密码（不要在地址里写 user:pass@）。')
    host = (parts.hostname or '').lower()
    if parts.scheme == 'https':
        pass
    elif parts.scheme == 'http' and allow_local_http and host in LOOPBACK:
        pass
    else:
        raise Unsupported('订阅地址必须是 https；仅本机回环可用 http 且需显式开关。')
    # 允许列表按“主机本身或其父域”匹配：填 example.com 可覆盖
    # sub.example.com，避免用户为每个订阅子域重复加条目。
    allowed = {str(name).strip().lower().lstrip('.') for name in allow_hosts if str(name).strip()}
    if not any(host == name or host.endswith('.' + name) for name in allowed):
        raise Unsupported('订阅主机不在显式允许列表内。')
    if port is not None and not 1 <= port <= 65535:
        raise Invalid('订阅地址端口无效。')
    return url


def fetch(url, allow_hosts, allow_local_http, max_bytes=MAX_BODY):
    checked = check_url(url, allow_hosts, allow_local_http)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), Redirects())
    request = urllib.request.Request(checked, headers={'User-Agent': 'agent2api-subscriptions/1'})
    try:
        with opener.open(request, timeout=TIMEOUT) as response:
            if response.status != 200:
                raise Unsupported('订阅接口没有返回 200。')
            if origin(response.geturl()) != origin(checked):
                raise Unsupported('订阅响应最终地址与请求不同源。')
            body = response.read(max_bytes + 1)
    except Unsupported:
        raise
    except urllib.error.HTTPError as exc:
        exc.close()
        raise Unsupported('订阅接口返回错误状态；不读取错误正文。')
    except (urllib.error.URLError, OSError):
        raise Unsupported('订阅接口不可达或超时。')
    if len(body) > max_bytes:
        raise Unsupported('订阅正文超过大小上限；不截断。')
    return body


def write_atomic(directory, name, data, mode=0o644):
    os.makedirs(directory, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=directory, prefix='.tmp-')
    try:
        with os.fdopen(fd, 'wb') as handle:
            handle.write(data)
        if os.name == 'posix':
            os.chmod(tmp, mode)
        target = os.path.join(directory, name)
        os.replace(tmp, target)
        return target
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def public_result(result):
    return {'nodes': [{key: value for key, value in node.items() if not key.startswith('_')}
                      for node in result['nodes']],
            'counts': result['counts'], 'skippedLines': result['skippedLines']}


def sidecar_nodes(result, group):
    nodes = []
    for node in result['nodes']:
        if node['scheme'] not in ('http', 'https', 'socks5', 'socks5h'):
            continue
        nodes.append({'id': f"sub-{node['id']}", 'protocol': node['scheme'],
                      'host': node['host'], 'port': node['port'], 'tier': 'cold',
                      'group': group, 'username': node.get('_username', ''),
                      'password': node.get('_password', ''), 'ready': True})
    return {'nodes': nodes}


def emit(result, directory, raw_lines, store_raw, sidecar_path=None, group='subscription'):
    newline = chr(10)
    payload = (json.dumps(public_result(result), ensure_ascii=False, indent=2) + newline).encode('utf-8')
    if store_raw:
        secret = newline.join(raw_lines) + newline
        write_atomic(directory, 'nodes.secret.txt', secret.encode('utf-8'), 0o600)
    write_atomic(directory, 'nodes.json', payload)
    if sidecar_path:
        body = (json.dumps(sidecar_nodes(result, group), ensure_ascii=False, indent=2) + newline).encode('utf-8')
        parent = os.path.dirname(os.path.abspath(sidecar_path)) or '.'
        os.makedirs(parent, exist_ok=True)
        fd, tmp = tempfile.mkstemp(dir=parent, prefix='.tmp-')
        with os.fdopen(fd, 'wb') as handle:
            handle.write(body)
        if os.name == 'posix':
            os.chmod(tmp, 0o600)
        os.replace(tmp, sidecar_path)
    return payload


def verify_artifact(path, expected):
    if not HEX64.match(expected):
        raise Invalid('sha256 必须是 64 位小写十六进制。')
    try:
        size = os.path.getsize(path)
    except OSError:
        raise Invalid('工件不存在或不可读。')
    if size > MAX_ARTIFACT:
        raise Unsupported('工件超过大小上限。')
    digest = hashlib.sha256()
    with open(path, 'rb') as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b''):
            digest.update(chunk)
    if digest.hexdigest() != expected:
        raise Unsupported('工件哈希与期望值不一致；拒绝使用。')
    return {'ok': True, 'bytes': size, 'sha256': expected}


def read_state(path):
    try:
        with open(path, 'rb') as handle:
            raw = handle.read(MAX_BODY + 1)
    except OSError:
        raise Invalid('状态文件不可读。')
    if len(raw) > MAX_BODY:
        raise Unsupported('状态文件超过大小上限。')
    try:
        state = json.loads(raw.decode('utf-8-sig'))
    except (ValueError, UnicodeDecodeError):
        raise Invalid('状态文件不是有效 UTF-8 JSON。')
    if type(state) is not dict or set(state) != {'url', 'allowHosts'}:
        raise Invalid('状态文件需要且仅需要 url 与 allowHosts。')
    hosts = state['allowHosts']
    if type(hosts) is not list or not hosts or any(
            not isinstance(host, str) or not host or len(host) > 253 for host in hosts):
        raise Invalid('allowHosts 必须是非空主机名数组。')
    if not isinstance(state['url'], str):
        raise Invalid('url 必须是字符串。')
    return state


def main(argv):
    parser = argparse.ArgumentParser(add_help=True, description='订阅控制面（不注入转发）')
    sub = parser.add_subparsers(dest='command', required=True)
    parse_cmd = sub.add_parser('parse', help='解析本地订阅正文')
    parse_cmd.add_argument('--in', dest='source', required=True)
    parse_cmd.add_argument('--out', required=True)
    parse_cmd.add_argument('--store-raw', action='store_true')
    parse_cmd.add_argument('--emit-sidecar')
    parse_cmd.add_argument('--group', default='subscription')
    fetch_cmd = sub.add_parser('fetch', help='拉取订阅并解析')
    fetch_cmd.add_argument('--state', required=True)
    fetch_cmd.add_argument('--out', required=True)
    fetch_cmd.add_argument('--store-raw', action='store_true')
    fetch_cmd.add_argument('--allow-local-http', action='store_true')
    fetch_cmd.add_argument('--emit-sidecar')
    fetch_cmd.add_argument('--group', default='subscription')
    verify_cmd = sub.add_parser('verify', help='校验内核工件哈希')
    verify_cmd.add_argument('--file', required=True)
    verify_cmd.add_argument('--sha256', required=True)
    args = parser.parse_args(argv)

    try:
        if args.command == 'verify':
            payload = json.dumps(verify_artifact(args.file, args.sha256),
                                 ensure_ascii=False).encode('utf-8') + b'\n'
            sys.stdout.buffer.write(payload)
            return 0
        if args.command == 'parse':
            try:
                with open(args.source, 'rb') as handle:
                    body = handle.read(MAX_BODY + 1)
            except OSError:
                raise Invalid('订阅正文不可读。')
            if len(body) > MAX_BODY:
                raise Unsupported('订阅正文超过大小上限；不截断。')
        else:
            state = read_state(args.state)
            body = fetch(state['url'], state['allowHosts'], args.allow_local_http)
        result, lines = analyze(body)
        raw = [line for line in lines if '://' in line]
        payload = emit(result, args.out, raw, args.store_raw, args.emit_sidecar, args.group)
    except Unsupported as exc:
        sys.stderr.buffer.write(f'拒绝处理：{exc}\n'.encode('utf-8'))
        return 3
    except Invalid as exc:
        sys.stderr.buffer.write(f'输入错误：{exc}\n'.encode('utf-8'))
        return 2
    except (ValueError, OSError, RecursionError):
        sys.stderr.buffer.write('输入错误：不回显输入内容。\n'.encode('utf-8'))
        return 2
    sys.stdout.buffer.write(payload)
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))