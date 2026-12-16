import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const base = process.argv[2] || 'upstream/main';
const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
const paths = [
  'desktop-tauri/src-tauri/server/src',
  'desktop-tauri/ui-islands/src', 'desktop-tauri/ui-shared', 'desktop-tauri/ui-kit',
  'desktop-tauri/ui', ':(exclude)desktop-tauri/ui/islands/**', ':(exclude)desktop-tauri/ui/i18n/**',
];

function inventory(commit) {
  const diff = git('diff', '--no-ext-diff', '--no-textconv', '--no-renames', '--numstat', '-z',
    '--diff-filter=MDT', commit, '--', ...paths);
  return diff.split('\0').filter(Boolean).map(row => {
    const [added, deleted, ...name] = row.split('\t');
    return { file: name.join('\t'), added: Number(added), deleted: Number(deleted) };
  }).filter(row => /\.(?:rs|sql|[cm]?[jt]sx?|css|html|json)$/.test(row.file));
}

function report(title, rows) {
  const added = rows.reduce((sum, row) => sum + row.added, 0);
  const deleted = rows.reduce((sum, row) => sum + row.deleted, 0);
  console.log(`${title}: ${rows.length} files (+${added} / -${deleted})`);
}

try {
  const commit = git('rev-parse', '--verify', '--end-of-options', `${base}^{commit}`).trim();
  const changes = inventory(commit);
  console.log(`${base} (${commit.slice(0, 8)}) → 工作区：官方已有源码差异（含测试）`);
  const server = row => row.file.startsWith('desktop-tauri/src-tauri/server/');
  for (const [name, rows] of [['Server', changes.filter(server)], ['Web', changes.filter(row => !server(row))]]) {
    report(name, rows);
    for (const { file, added, deleted } of rows) console.log(`  +${added}\t-${deleted}\t${file}`);
  }
  report('合计', changes);
} catch {
  console.error(`无法生成清单，请确认本地 Git 仓库及基准版本：${base}`);
  process.exitCode = 1;
}
