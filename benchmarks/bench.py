#!/usr/bin/env python3
"""Public decidertest benchmark harness. See benchmarks/README.md.

  bench.py truth CASE...                 find a planted case's failing tests by running the
                                         workspace's tests with and without the patch
  bench.py run --decidertest BIN --config NAME [--case ID ...] [--note TEXT]
                                         one selection per case; writes runs/<date>_<config>_<case>.json
  bench.py table [--config NAME ...] [--case ID ...]
                                         Markdown table of the recorded runs (latest per case and config)
  bench.py compare [--ref NAME] [--config NAME ...] [--repeat]
                                         per case, each config's tokens and selection against a reference
  bench.py summary [--first]             one row per config: totals over every case

The key comes from PERPLEXITY_API_KEY only. It is passed to decidertest in its environment and
never written anywhere; each run gets a fresh HOME, so no key file and no answer cache carry over.
Repositories are cloned (blobless) into benchmarks/.work/ at the pinned commits; nothing of theirs is
committed here.
"""
import argparse, datetime, json, os, re, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
WORK = os.path.join(HERE, '.work')
SCHEMA = 1


def load_cases():
    with open(os.path.join(HERE, 'cases.json')) as f:
        return json.load(f)


def git(repo_dir, *args, capture=False):
    out = subprocess.run(['git', '-C', repo_dir, *args], check=True, text=True,
                         stdout=subprocess.PIPE if capture else subprocess.DEVNULL)
    return out.stdout if capture else None


def prepare(repo, case):
    """A clean checkout of the case: its commit, or its base with its patch applied."""
    d = os.path.join(WORK, repo['id'])
    if not os.path.isdir(os.path.join(d, '.git')):
        os.makedirs(WORK, exist_ok=True)
        subprocess.run(['git', 'clone', '-q', '--filter=blob:none', repo['url'], d], check=True)
    ref = case['commit'] if case['kind'] == 'commit' else case['base']
    git(d, 'fetch', '-q', 'origin', ref) if subprocess.run(['git', '-C', d, 'cat-file', '-e', ref + '^{commit}'],
                                                             stderr=subprocess.DEVNULL).returncode else None
    git(d, 'checkout', '-q', '-f', ref)
    git(d, 'clean', '-q', '-f', '-d')
    if case['kind'] == 'planted':
        git(d, 'apply', os.path.join(HERE, 'patches', case['id'] + '.patch'))
    return d


def tool_env(home):
    """The caller's environment with a fresh HOME; cargo and rustup keep their own homes."""
    env = dict(os.environ)
    real = os.path.expanduser('~')
    env.setdefault('CARGO_HOME', os.path.join(real, '.cargo'))
    env.setdefault('RUSTUP_HOME', os.path.join(real, '.rustup'))
    env['HOME'] = home
    for k in list(env):
        if k.startswith('DECIDERTEST_'):
            del env[k]
    return env


def flat_toml(text):
    """`[section]` / `key = value` lines of a config file as {"section.key": value}."""
    out, section = {}, ''
    for line in text.splitlines():
        line = line.split('#', 1)[0].strip()
        if not line:
            continue
        m = re.fullmatch(r'\[([^\]]+)\]', line)
        if m:
            section = m.group(1).strip() + '.'
            continue
        k, v = (x.strip() for x in line.split('=', 1))
        out[section + k] = json.loads(v) if not v.startswith("'") else v.strip("'")
    return out


# ---- truth: failing tests of a planted bug ----

def test_targets(d, env):
    """Compiled test-binary crate name -> workspace package names (from cargo metadata)."""
    meta = json.loads(subprocess.run(['cargo', 'metadata', '--no-deps', '--format-version', '1'], cwd=d, env=env,
                                     check=True, text=True, stdout=subprocess.PIPE).stdout)
    out = {}
    for p in meta['packages']:
        for t in p['targets']:
            out.setdefault(t['name'].replace('-', '_'), set()).add(p['name'])
    return out


def failing(d, env):
    """(packages, test path) of every failing test of `cargo test --workspace --no-fail-fast`, doc tests excluded."""
    targets = test_targets(d, env)
    run = subprocess.run(['cargo', 'test', '--workspace', '--no-fail-fast'], cwd=d, env=env, text=True,
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    fails, pkgs = set(), None
    for line in run.stdout.splitlines():
        # The binary's file name is `<crate>-<hash>` (under deps/, or build/<crate>/<hash>/out/ in newer cargo).
        m = re.match(r'\s+Running .*\((?:.*[/\\])?([^/\\]+)-[0-9a-f]{8,}(\.exe)?\)\s*$', line)
        if m:
            pkgs = targets.get(m.group(1), {'?' + m.group(1)})
            continue
        if line.strip().startswith('Doc-tests'):
            pkgs = None
            continue
        m = re.match(r'test (\S+) \.\.\. FAILED', line)
        if m and pkgs:
            # Test targets of the same name in several packages (say `testsuite`) are not told
            # apart here; the test is matched against each of them.
            fails.add((tuple(sorted(pkgs)), m.group(1)))
    if run.returncode != 0 and not fails and 'error[' in run.stdout:
        sys.exit('the workspace does not build:\n' + run.stdout[-3000:])
    return fails


def cmd_truth(args):
    cases = load_cases()
    repos = {r['id']: r for r in cases['repos']}
    for case in cases['cases']:
        if case['id'] not in args.case or case['kind'] != 'planted':
            continue
        home = tempfile.mkdtemp(prefix='dt-bench-')
        env = tool_env(home)
        env['CARGO_TARGET_DIR'] = os.path.join(WORK, 'target-' + case['repo'])
        repo = repos[case['repo']]
        d = prepare(repo, dict(case, kind='commit', commit=case['base']))
        before = failing(d, env)
        d = prepare(repo, case)
        after = failing(d, env)
        case['failing'] = [{'packages': list(p), 'test': t} for p, t in sorted(after - before)]
        case['failing_at_base'] = len(before)
        print(f"{case['id']}: {len(case['failing'])} failing ({len(before)} already failing at base)")
        shutil.rmtree(home, ignore_errors=True)
    with open(os.path.join(HERE, 'cases.json'), 'w') as f:
        json.dump(cases, f, indent=2)
        f.write('\n')


# ---- run: one selection per case ----

def score(report, case):
    cands = report['candidates']
    sel = [c for c in cands if c['selected']]
    caught, missed = [], []
    for f in case.get('failing', []):
        hit = [c for c in cands if c['package'] in f['packages']
               and ((c['module'] + '::' + c['name']) if c['module'] else c['name']) == f['test']]
        name = f"{'|'.join(f['packages'])} {f['test']}"
        if any(c['selected'] for c in hit):
            caught.append(name)
        elif hit:
            c = hit[0]
            missed.append({'test': name, 'why': 'not selected', 'score': c['score'], 'nouls': c['nouls'],
                           'ranks': c['ranks'], 'reasons': c['reasons']})
        else:
            missed.append({'test': name, 'why': 'not a candidate (out of reach, or invisible to the syn scan)'})
    return sel, caught, missed


def cmd_run(args):
    if not os.environ.get('PERPLEXITY_API_KEY'):
        sys.exit('set PERPLEXITY_API_KEY (the only place the harness takes the key from)')
    cases = load_cases()
    repos = {r['id']: r for r in cases['repos']}
    cfg_path = os.path.join(HERE, 'configs', args.config + '.toml')
    cfg_text = open(cfg_path).read()
    binary = os.path.abspath(args.decidertest)
    for case in cases['cases']:
        if args.case and case['id'] not in args.case:
            continue
        d = prepare(repos[case['repo']], case)
        home = tempfile.mkdtemp(prefix='dt-bench-')
        out = os.path.join(home, 'report.json')
        cmd = [binary, '--runner', 'cargo', '--format', 'json', '--json', out, '--config', cfg_path]
        cmd += ['--commit', case['commit']] if case['kind'] == 'commit' else ['--uncommitted']
        started = time.time()
        run = subprocess.run(cmd, cwd=d, env=tool_env(home), text=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        wall = time.time() - started
        if run.returncode != 0 or not os.path.exists(out):
            shutil.rmtree(home, ignore_errors=True)
            sys.exit(f"{case['id']}: decidertest exited {run.returncode}:\n{run.stderr[-2000:]}")
        report = json.load(open(out))
        shutil.rmtree(home, ignore_errors=True)
        sel, caught, missed = score(report, case)
        dec = report['decider']
        total = dec.get('total') or {}
        settings = flat_toml(cfg_text)
        record = {
            'schema': SCHEMA,
            'date': datetime.date.today().isoformat(),
            'note': args.note,
            'decidertest_version': report['version'],
            'config': args.config,
            'settings': settings,
            'model': settings.get('decider.model', 'pplx-decider-v1.3'),
            'case': case['id'],
            'repo': case['repo'],
            'kind': case['kind'],
            'ref': case.get('commit') or case['base'],
            'tests_in_reach': len(report['candidates']),
            'must_run': sum(1 for c in report['candidates'] if c['must']),
            'questions': total.get('asked', 0),
            'requests': total.get('requests', 0),
            'splits': total.get('splits', 0),
            'rate_limited': total.get('rate_limited', 0),
            'input_tokens': total.get('input_tokens', 0),
            'cost_usd': round(total.get('est_cost_usd', 0.0), 6),
            'decider_s': round(total.get('ms', 0) / 1000, 1),
            'wall_s': round(wall, 1),
            'decider_error': dec.get('error') or dec.get('off_reason'),
            'selected': len(sel),
            'selected_tests': sorted(f"{c['package']} {c['module']}::{c['name']}" for c in sel),
            'failing': len(case.get('failing', [])),
            'caught': caught,
            'missed': missed,
        }
        os.makedirs(os.path.join(HERE, 'runs'), exist_ok=True)
        base = os.path.join(HERE, 'runs', f"{record['date']}_{args.config}_{case['id']}")
        path, n = base + '.json', 2
        while os.path.exists(path):  # never rewrite an earlier run
            path, n = f'{base}_{n}.json', n + 1
        with open(path, 'w') as f:
            json.dump(record, f, indent=1)
            f.write('\n')
        print(f"{case['id']:32} {args.config:14} reach {record['tests_in_reach']:5} sel {record['selected']:5} "
              f"tok {record['input_tokens']:9} ${record['cost_usd']:.4f} req {record['requests']:3} "
              f"{record['wall_s']:5.1f}s caught {len(caught)}/{record['failing']} 429s {record['rate_limited']}"
              + (f" ERROR {record['decider_error']}" if record['decider_error'] else ''))


# ---- table ----

def cmd_table(args):
    runs = {}
    for name in sorted(os.listdir(os.path.join(HERE, 'runs'))):
        if not name.endswith('.json'):
            continue
        r = json.load(open(os.path.join(HERE, 'runs', name)))
        if (args.config and r['config'] not in args.config) or (args.case and r['case'] not in args.case):
            continue
        runs[(r['case'], r['config'])] = r  # sorted by date: the latest wins
    order = {c['id']: i for i, c in enumerate(load_cases()['cases'])}
    print('| Case | Config | Version | Reach | Must | Questions | Requests | Input tokens | Cost | Time | Selected | Failing caught |')
    print('|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|')
    for (case, cfg), r in sorted(runs.items(), key=lambda kv: (order.get(kv[0][0], 99), kv[0][1])):
        caught = f"{len(r['caught'])} of {r['failing']}" if r['failing'] else ''
        err = ' (error: fell back)' if r['decider_error'] else ''
        print(f"| {case} | {cfg} | {r['decidertest_version']} | {r['tests_in_reach']:,} | {r['must_run']:,} | {r['questions']:,} | "
              f"{r['requests']} | {r['input_tokens']:,} | ${r['cost_usd']:.4f} | {r['wall_s']} s | {r['selected']:,}{err} | {caught} |")


def latest_runs():
    runs = {}
    for name in sorted(os.listdir(os.path.join(HERE, 'runs'))):
        if name.endswith('.json'):
            r = json.load(open(os.path.join(HERE, 'runs', name)))
            runs.setdefault((r['case'], r['config']), []).append(r)
    return runs


def cmd_compare(args):
    """Per case: each config against a reference config (its latest run; or its first and latest
    runs against each other, with --repeat): tokens, selected, overlap, failing tests caught."""
    runs = latest_runs()
    order = {c['id']: i for i, c in enumerate(load_cases()['cases'])}
    print('| Case | Config | Input tokens | vs ref | Requests | Time | Selected | Both | Lost | New | Caught |')
    print('|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|')
    for case in sorted({k[0] for k in runs}, key=lambda c: order.get(c, 99)):
        refs = runs.get((case, args.ref))
        if not refs:
            continue
        ref = refs[0] if args.repeat else refs[-1]
        rset = set(ref['selected_tests'])
        rows = [(args.ref + (' (2nd)' if args.repeat else ''), refs[-1])] if args.repeat else []
        rows += [(cfg, runs[(case, cfg)][-1]) for cfg in args.config or [] if (case, cfg) in runs]
        rows = [(args.ref, ref)] + rows
        for cfg, r in rows:
            sset = set(r['selected_tests'])
            d = (r['input_tokens'] - ref['input_tokens']) / ref['input_tokens'] * 100 if ref['input_tokens'] else 0
            caught = f"{len(r['caught'])} of {r['failing']}" if r['failing'] else ''
            err = ' (error)' if r['decider_error'] else ''
            print(f"| {case} | {cfg} | {r['input_tokens']:,} | {d:+.0f}% | {r['requests']} | {r['wall_s']} s | {r['selected']:,}{err} | "
                  f"{len(sset & rset):,} | {len(rset - sset):,} | {len(sset - rset):,} | {caught} |")


def cmd_summary(args):
    """One row per config: totals over every case, from each case's latest run (or first, --first)."""
    runs = latest_runs()
    configs = sorted({k[1] for k in runs})
    print('| Config | Cases | Input tokens | vs default | Requests | Time | Selected | Failing tests caught | Of those discoverable |')
    print('|---|---:|---:|---:|---:|---:|---:|---:|---:|')
    base = sum(v[-1]['input_tokens'] for k, v in runs.items() if k[1] == 'default')
    for cfg in configs:
        rs = [v[0] if args.first else v[-1] for k, v in runs.items() if k[1] == cfg]
        tok = sum(r['input_tokens'] for r in rs)
        fail = sum(r['failing'] for r in rs)
        caught = sum(len(r['caught']) for r in rs)
        disc = caught + sum(1 for r in rs for m in r['missed'] if m['why'] == 'not selected')
        print(f"| {cfg} | {len(rs)} | {tok:,} | {(tok - base) / base * 100:+.0f}% | {sum(r['requests'] for r in rs)} | "
              f"{sum(r['wall_s'] for r in rs):.0f} s | {sum(r['selected'] for r in rs):,} | {caught} of {fail} | {caught} of {disc} |")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest='cmd', required=True)
    t = sub.add_parser('truth')
    t.add_argument('case', nargs='+')
    r = sub.add_parser('run')
    r.add_argument('--decidertest', required=True, help='path to the cargo-decidertest binary')
    r.add_argument('--config', required=True, help='a file name in configs/, without .toml')
    r.add_argument('--case', action='append', help='case id (default: every case)')
    r.add_argument('--note', default='')
    tb = sub.add_parser('table')
    tb.add_argument('--config', action='append')
    tb.add_argument('--case', action='append')
    c = sub.add_parser('compare')
    c.add_argument('--ref', default='default')
    c.add_argument('--config', action='append')
    c.add_argument('--repeat', action='store_true', help="also compare the reference's first and latest runs")
    sm = sub.add_parser('summary')
    sm.add_argument('--first', action='store_true', help="use each case's first run instead of its latest")
    a = ap.parse_args()
    {'truth': cmd_truth, 'run': cmd_run, 'table': cmd_table, 'compare': cmd_compare, 'summary': cmd_summary}[a.cmd](a)


if __name__ == '__main__':
    main()
