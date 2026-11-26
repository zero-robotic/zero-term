#!/usr/bin/env python3
"""Build the same benchmark against a baseline commit and the current worktree.
Requires macOS/Linux /bin/sh and a working GPU. Does not alter either Git ref.
"""
import argparse
import json
import pathlib
import re
import shutil
import statistics
import subprocess
import tarfile
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
p = argparse.ArgumentParser(description=__doc__)
p.add_argument('--baseline', default='143e4ae')
p.add_argument('--rounds', type=int, default=3)
p.add_argument('--output', type=pathlib.Path, default=ROOT / 'target/kitty-comparison')
p.add_argument('--target-dir', type=pathlib.Path)
a = p.parse_args()
if a.rounds < 2:
    p.error('--rounds must be at least 2')
a.output = a.output.resolve()
a.output.mkdir(parents=True, exist_ok=True)
target = (a.target_dir or a.output / 'build').resolve()
commit = subprocess.check_output(['git', 'rev-parse', a.baseline + '^{commit}'], cwd=ROOT, text=True).strip()
name = 'app::benchmarks::performance_report'
pattern = re.compile(r'BENCH (\w+) n=(\d+) median=([\d.]+) p95=([\d.]+) min=([\d.]+) max=([\d.]+) unit=(\S+)')

def build(path, label):
    result = subprocess.run(['cargo', 'test', '--release', '--locked', '--no-run', '--message-format=json', '--target-dir', str(target)], cwd=path, text=True, stdout=subprocess.PIPE, check=True)
    executables = []
    for line in result.stdout.splitlines():
        try:
            item = json.loads(line)
        except json.JSONDecodeError:
            continue
        if item.get('reason') == 'compiler-artifact' and item.get('profile', {}).get('test') and item.get('executable'):
            executables.append(item['executable'])
    if len(executables) != 1:
        raise RuntimeError(f'Expected one test executable: {executables}')
    binary = a.output / (label + '-tests')
    shutil.copy2(executables[0], binary)
    return binary

with tempfile.TemporaryDirectory(prefix='zero-term-baseline-') as directory:
    baseline = pathlib.Path(directory)
    archive = a.output / 'baseline.tar'
    with archive.open('wb') as f:
        subprocess.run(['git', 'archive', commit], cwd=ROOT, stdout=f, check=True)
    with tarfile.open(archive) as tar:
        tar.extractall(baseline, filter='data')
    archive.unlink()
    shutil.copy2(ROOT / 'src/benchmarks.rs', baseline / 'src/benchmarks.rs')
    with (baseline / 'src/app.rs').open('a') as f:
        f.write('\n#[cfg(test)]\n#[path="benchmarks.rs"] mod benchmarks;\n')
    binaries = {'baseline': build(baseline, 'baseline'), 'kitty': build(ROOT, 'kitty')}
    samples = {'baseline': [], 'kitty': []}
    for round_no in range(a.rounds):
        for label in (['baseline', 'kitty'] if round_no % 2 == 0 else ['kitty', 'baseline']):
            print(f'Round {round_no+1}/{a.rounds}: {label}', flush=True)
            result = subprocess.run([str(binaries[label]), name, '--exact', '--ignored', '--nocapture', '--test-threads=1'], cwd=ROOT, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            (a.output / f'{label}-{round_no+1}.log').write_text(result.stdout)
            result.check_returncode()
            values = {m[0]: {'n': int(m[1]), 'median': float(m[2]), 'p95': float(m[3]), 'min': float(m[4]), 'max': float(m[5]), 'unit': m[6]} for m in pattern.findall(result.stdout)}
            if len(values) != 5:
                raise RuntimeError('Incomplete benchmark output')
            samples[label].append(values)
    summary = {}
    for metric in samples['baseline'][0]:
        before = statistics.median(s[metric]['median'] for s in samples['baseline'])
        after = statistics.median(s[metric]['median'] for s in samples['kitty'])
        summary[metric] = {'baseline': before, 'kitty': after, 'change_percent': (after/before-1)*100, 'unit': samples['baseline'][0][metric]['unit']}
    report = {'baseline_commit': commit, 'rounds': a.rounds, 'rustc': subprocess.check_output(['rustc','--version'],text=True).strip(), 'samples': samples, 'summary': summary}
    (a.output / 'results.json').write_text(json.dumps(report, indent=2)+'\n')
    print(json.dumps(summary, indent=2))
