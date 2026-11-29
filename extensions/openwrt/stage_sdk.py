#!/usr/bin/env python3
"""Offline OpenWrt SDK package preparation/assembly. Never execute a supplied ELF."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import struct
import sys

VERSION = '3.6.1'
NAME = 'agent2api'
ARCH = {'aarch64': 183, 'x86_64': 62}
SOURCE = 'c176df7c63d51825f0ec841a618773d69584af12'
UI_LOCK = 'ui-3.6.1-manifest.json'
LOCK_DIGEST = 'a33b7fbaa73e307f3f1f8b9e29aac5076f4e36c7bd45006359daa76334df8a72'
CONFIG = 'files/agent2api.config'
INIT = 'files/agent2api.init'
TEMPLATES = ('Makefile', UI_LOCK, CONFIG, INIT)
HERE = Path(__file__).absolute().parent
MIB = 1024 * 1024


class Invalid(ValueError):
    pass


def require(ok, message):
    if not ok:
        raise Invalid(message)


def plain(path, kind=None):
    """Check every component, including Windows junctions; do not normalize '..' away."""
    p = Path(path)
    require('..' not in p.parts, '路径不能含 ..')
    p = p.absolute()
    for item in (*reversed(p.parents), p):
        s = item.lstat()
        require(not stat.S_ISLNK(s.st_mode) and not getattr(s, 'st_file_attributes', 0) & 0x400,
                f'拒绝软链或重解析点：{item}')
        if item != p or kind == 'dir':
            require(stat.S_ISDIR(s.st_mode), f'不是目录：{item}')
        elif kind == 'file':
            require(stat.S_ISREG(s.st_mode), f'不是普通文件：{item}')
    return p


def read_plain(path, limit, expected_size=None):
    p = plain(path, 'file')
    flags = os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0) | getattr(os, 'O_NONBLOCK', 0) | getattr(os, 'O_BINARY', 0)
    with os.fdopen(os.open(p, flags), 'rb') as f:
        info = os.fstat(f.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_size <= limit, '文件类型或大小异常')
        require(expected_size is None or info.st_size == expected_size, '资源大小与锁定清单不符')
        data = f.read(info.st_size + 1)
        require(len(data) == info.st_size, '文件在读取期间发生变化')
        return data


def json_object(raw):
    def distinct(pairs):
        obj = {}
        for k, v in pairs:
            require(k not in obj, 'JSON 中存在重复键')
            obj[k] = v
        return obj
    obj = json.loads(raw, object_pairs_hook=distinct)
    require(isinstance(obj, dict), 'JSON 对象无效')
    return obj


def trusted_release(path, arch):
    r = json_object(read_plain(path, 2048))
    require(set(r) == {'name', 'version', 'arch', 'source_commit', 'sha256'}
            and r['name'] == 'agent2api-server' and r['version'] == VERSION
            and r['arch'] == arch and r['source_commit'] == SOURCE,
            '可信构建记录的名称、版本、来源提交或架构不匹配')
    require(isinstance(r['sha256'], str) and re.fullmatch('[0-9a-fA-F]{64}', r['sha256']), '可信 SHA-256 无效')
    r['sha256'] = r['sha256'].lower()
    return r


def validate_server(data, release):
    require(hashlib.sha256(data).hexdigest() == release['sha256'], 'server 与离线可信构建记录 SHA-256 不符')
    require(len(data) >= 64 and data[:7] == b'\x7fELF\x02\x01\x01' and data[7] in (0, 3), '需 Linux/通用 ABI 的 64 位小端 ELF')
    etype, machine, version, entry, phoff = struct.unpack_from('<HHIQQ', data, 16)
    ehsize, phsize, num = struct.unpack_from('<HHH', data, 52)
    require(etype in (2, 3) and machine == ARCH[release['arch']] and version == 1, 'ELF 架构或类型不符')
    require(ehsize == 64 and phsize == 56 and 0 < num <= 1024 and phoff >= ehsize
            and phoff + num * phsize <= len(data), 'ELF 程序头无效')
    executable = False
    for index in range(num):
        typ, flags, pos, vaddr, _, size, mem, _ = struct.unpack_from('<IIQQQQQQ', data, phoff + index * phsize)
        require(typ != 3, '需静态 ELF，不接受依赖系统解释器的二进制')
        if typ == 1:
            require(size <= mem and pos + size <= len(data), 'ELF 段越界')
            executable |= bool(flags & 1) and vaddr <= entry < vaddr + size
        require(typ != 2, '需静态 ELF，不接受动态段或外部共享库依赖')
    require(executable, 'ELF 缺少覆盖入口的可执行段')


def load_ui_lock(template):
    raw = read_plain(template / UI_LOCK, MIB)
    require(hashlib.sha256(raw.replace(b'\r\n', b'\n')).hexdigest() == LOCK_DIGEST, '内置 UI 清单损坏')
    lock = json_object(raw)
    require(lock.get('source_commit') == SOURCE and lock.get('package_version') == VERSION, 'UI 清单版本不符')
    raw_entries = lock.get('files')
    require(isinstance(raw_entries, list), 'UI 清单 files 必须是数组')
    entries = {}
    for entry in raw_entries:
        require(isinstance(entry, dict) and set(entry) == {'path', 'size', 'sha256'}, 'UI 清单条目字段无效')
        rel = entry['path']
        require(isinstance(rel, str) and rel not in entries and not Path(rel).is_absolute()
                and '..' not in Path(rel).parts and bool(re.fullmatch(r'[A-Za-z0-9_@+./-]+', rel)),
                'UI 清单路径无效或重复')
        require(isinstance(entry['size'], int) and 0 <= entry['size'] <= 32 * MIB,
                'UI 清单大小无效')
        require(isinstance(entry['sha256'], str) and re.fullmatch(r'[0-9a-fA-F]{64}', entry['sha256']),
                'UI 清单摘要无效')
        entries[rel] = (entry['size'], entry['sha256'].lower())
    require(len(entries) == 169 and {'index.html', 'login.html'} <= entries.keys(), 'UI 清单不完整')
    return entries


def check_tree(root, files):
    """Reject extra/missing files before opening their contents, don't follow directory links."""
    directories = {str(p.as_posix()) for f in files for p in Path(f).parents if p != Path('.')}
    def visit(folder, prefix):
        seen = set()
        for child in folder.iterdir():
            name = prefix + child.name
            if name in directories:
                seen |= visit(plain(child, 'dir'), name + '/')
            else:
                require(name in files, f'拒绝清单以外的文件或目录：{name}')
                plain(child, 'file')
                seen.add(name)
        return seen
    require(visit(plain(root, 'dir'), '') == set(files), '缺少清单所需文件')


def verified_ui(ui, lock):
    check_tree(ui, lock)
    result = {}
    for rel, (size, sha) in lock.items():
        data = read_plain(ui / rel, 32 * MIB, size)
        require(hashlib.sha256(data).hexdigest() == sha, f'网页资源摘要不符：{rel}')
        result[rel] = data
    return result


def sdk_arch(sdk):
    plain(sdk / 'rules.mk', 'file')
    text = read_plain(sdk / '.config', 16 * MIB).decode('utf-8').replace('\r\n', '\n')
    arch = re.findall(r'^CONFIG_ARCH="([^"]+)"$', text, re.M)
    if not arch:
        arch = re.findall(r'^CONFIG_(aarch64|x86_64)=y$', text, re.M)
    require(len(arch) == 1 and arch[0] in ARCH, 'SDK 未配置受支持的唯一目标架构：aarch64 或 x86_64')
    return arch[0]


def mkdir_plain(path):
    if os.path.lexists(path):
        return plain(path, 'dir')
    parent = mkdir_plain(path.parent)
    target = parent / path.name
    target.mkdir(mode=0o755)
    if os.name == 'posix':
        target.chmod(0o755)
    return plain(target, 'dir')


def put(root, rel, data, mode):
    target = root / rel
    mkdir_plain(target.parent)
    # O_EXCL + O_CREAT never truncate existing files, dangling links included.
    flags = os.O_CREAT | os.O_EXCL | os.O_WRONLY | getattr(os, 'O_BINARY', 0) | getattr(os, 'O_NOFOLLOW', 0)
    with os.fdopen(os.open(target, flags, mode), 'wb') as f:
        f.write(data)
        if os.name == 'posix':
            os.fchmod(f.fileno(), mode)


def load_inputs(server, ui, record, arch, lock):
    release = trusted_release(record, arch)
    binary = read_plain(server, 256 * MIB)
    validate_server(binary, release)
    return release, binary, verified_ui(ui, lock)


def prepare(sdk, server, ui, record):
    template = plain(HERE / 'feed' / NAME, 'dir')
    check_tree(template, TEMPLATES)
    arch = sdk_arch(sdk)
    release, binary, web = load_inputs(server, ui, record, arch, load_ui_lock(template))
    payload = {p: read_plain(template / p, MIB) for p in TEMPLATES}
    recipe = payload['Makefile'].replace(b'__AGENT2API_SERVER_SHA256__', release['sha256'].encode('ascii'))
    require(recipe != payload['Makefile'] and b'__AGENT2API_SERVER_SHA256__' not in recipe,
            '模板必须且只能包含一个 server 摘要占位符')
    payload['Makefile'] = recipe
    payload['stage_sdk.py'] = read_plain(Path(__file__), MIB)
    payload['prebuilt/agent2api-server'] = binary
    payload['prebuilt/release.json'] = (json.dumps(release, sort_keys=True) + '\n').encode('ascii')
    payload.update({'prebuilt/ui/' + p: data for p, data in web.items()})
    dest = plain(sdk / 'package', 'dir') / NAME
    dest.mkdir()  # Exclusive reservation: never replace an existing feed or link.
    for p, data in payload.items():
        put(dest, p, data, 0o755 if p == 'prebuilt/agent2api-server' else 0o644)
    return dest


def assembly_dest(sdk, dest, arch):
    sdk = plain(sdk, 'dir')
    require('..' not in dest.parts, '构造目标不能包含 ..')
    try:
        parts = dest.absolute().relative_to(sdk).parts
    except ValueError:
        raise Invalid('目标不在 SDK 内') from None
    a = re.escape(arch)
    require(len(parts) == 5 and parts[0] == 'build_dir'
            and re.fullmatch('target-' + a + r'(?:[_-][A-Za-z0-9_.-]+)?', parts[1])
            and parts[2] == f'{NAME}-{VERSION}' and parts[3] == '.pkgdir' and parts[4] == NAME,
            '只允许该架构、版本的 SDK build_dir/<package>/.pkgdir/agent2api')
    plain(sdk.joinpath(*parts[:3]), 'dir')  # SDK must have created its own build dir.
    if os.path.lexists(dest):
        items = list(plain(dest, 'dir').iterdir())
        # Some opkg generations create an empty CONTROL before Package/install.
        require(not items or (len(items) == 1 and items[0].name == 'CONTROL'
                              and not any(plain(items[0], 'dir').iterdir())), '包构造目录非空，拒绝覆盖或裹入其它文件')
    mkdir_plain(dest)
    return dest


def assemble(sdk, dest, version, bundle=None):
    require(version == VERSION, '配方版本与固定宿主版本不符')
    arch = sdk_arch(sdk)
    b = plain(bundle if bundle is not None else HERE, 'dir')
    pre = b / 'prebuilt'
    lock = load_ui_lock(b)
    mk = read_plain(b / 'Makefile', MIB)
    expected_sha = hashlib.sha256(read_plain(pre / 'agent2api-server', 256 * MIB)).hexdigest().encode('ascii')
    require(b'AGENT2API_SERVER_SHA256:=' + expected_sha in mk,
            '配方固定摘要与 server 文件不匹配；请重新 stage 后再打包')
    check_tree(pre, {'agent2api-server', 'release.json', *('ui/' + p for p in lock)})
    _, binary, web = load_inputs(pre / 'agent2api-server', pre / 'ui', pre / 'release.json', arch, lock)
    init = read_plain(b / INIT, MIB).replace(b'\r\n', b'\n')
    config = read_plain(b / CONFIG, MIB).replace(b'\r\n', b'\n')
    root = assembly_dest(sdk, dest, arch)
    put(root, 'usr/sbin/agent2api-server', binary, 0o755)
    put(root, 'etc/init.d/agent2api', init, 0o755)
    put(root, 'etc/config/agent2api', config, 0o600)
    for p, data in web.items():
        put(root, 'usr/share/agent2api/ui/' + p, data, 0o644)


def main():
    parser = argparse.ArgumentParser(description='OpenWrt SDK 离线准备；不执行二进制、不开服务、不下载。')
    cmd = parser.add_subparsers(dest='cmd', required=True)
    p = cmd.add_parser('stage', help='生成独立 SDK package/agent2api')
    for flag in ('sdk', 'server', 'ui', 'trusted-release'):
        p.add_argument('--' + flag, type=Path, required=True)
    p = cmd.add_parser('install', help='仅供 SDK 在专用构造目录组包')
    p.add_argument('--sdk-root', type=Path, required=True)
    p.add_argument('--dest', type=Path, required=True)
    p.add_argument('--version', required=True)
    args = parser.parse_args()
    try:
        if args.cmd == 'stage':
            print('已生成 SDK 配方目录：', prepare(args.sdk, args.server, args.ui, args.trusted_release))
        else:
            assemble(args.sdk_root, args.dest, args.version)
            print('已验证并写入 SDK 包构造目录。')
        return 0
    except (OSError, ValueError, UnicodeError, KeyError) as exc:
        print('拒绝打包：', exc, file=sys.stderr)
        return 2


if __name__ == '__main__':
    raise SystemExit(main())
