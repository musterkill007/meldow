// Throwaway: what one job does. First the saved trial of this system as it is, then an ordinary first hour. The
// steps of that hour are taken from the branch when their turn comes, so a mistake in them can be repaired while
// the job still waits for its machine. The product stays the one of this commit. Always ends with an error.
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const root = resolve(import.meta.dirname, '../..');
const mac = process.platform === 'darwin';
// A word can be for one system only: win:saved.
const what = readFileSync(join(import.meta.dirname, 'what.txt'), 'utf8').trim().split(/\s+/)
  .filter(word => !word.startsWith(mac ? 'win:' : 'mac:')).map(word => word.replace(/^(win|mac):/, ''));
const env = { ...process.env, HOUR_SINCE: `${Date.now()}` };
const run = (command, args) => {
  const done = spawnSync(command, args, { cwd: root, stdio: 'inherit', env });
  console.log(`=== ${args.join(' ')}: ${done.status}`);
  return done.status === 0;
};
const said = (...args) => spawnSync('git', args, { cwd: root, encoding: 'utf8' }).stdout.trim();
const newest = () => {
  run('git', ['fetch', '-q', '--depth', '1', 'origin', process.env.GITHUB_REF_NAME]);
  const other = said('diff', '--name-only', 'HEAD', 'FETCH_HEAD').split('\n').filter(name => name && !name.startsWith('tools/hour/'));
  console.log(`=== this commit ${said('rev-parse', 'HEAD')}, newest steps ${said('rev-parse', 'FETCH_HEAD')}, other differences: ${other.length}`);
  if (other.length) console.log(`   not taken: ${other.slice(0, 5).join(', ')}`);
  else run('git', ['checkout', '-q', 'FETCH_HEAD', '--', 'tools/hour']);
};

// Windows machines are plenty. A mistake in the steps shows there first, for both systems.
if (!mac && what.includes('check') && !run(process.execPath, ['tools/hour/run.mjs', 'check'])) process.exit(1);
if (what.includes('saved')) run(process.execPath, [`tools/${mac ? 'mac-give' : 'win-give'}/run.mjs`]);
newest();
run(process.execPath, ['tools/hour/run.mjs', ...what.filter(word => word !== 'check' && word !== 'saved')]);
process.exit(1);
