#!/usr/bin/env python3
"""Exercise three-output workspace policies and record one clip per mode."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time

HARNESS = Path(__file__).with_name('desktop-harness.py')
OUTPUTS = ('villain-output', 'villain-output-2', 'villain-output-3')
POINTS = (420, 1240, 1980)
REGIONS = ((0, 960), (960, 720), (1680, 720))
COLORS = ('#21496d', '#744052', '#356345')


def run_mode(root, mode, display):
    directory = root / mode
    config_path = root / f'{mode}.toml'
    config = f'[compositor.workspace]\nmode = "{mode.removesuffix("_configured")}"\npredefined = 2\n'
    if mode == 'globally_unique':
        for output, (ids, dynamic) in zip(OUTPUTS, (([1], False), ([2, 4, 6], False), ([3, 8], True))):
            config += (f'\n[[compositor.output.display]]\nname = "{output}"\n'
                       f'workspaces = {{ count = {len(ids)}, dynamic = {str(dynamic).lower()}, ids = {ids} }}\n')
    if mode == 'independent_configured':
        for output, count, dynamic in zip(OUTPUTS, (1, 3, 2), (False, False, True)):
            config += (f'\n[[compositor.output.display]]\nname = "{output}"\n'
                       f'workspaces = {{ count = {count}, dynamic = {str(dynamic).lower()} }}\n')
    config_path.write_text(config)
    command = [sys.executable, str(HARNESS), '--run', str(directory)]

    def call(*args):
        completed = subprocess.run(command + list(args), check=True, text=True,
                                   capture_output=True, timeout=90)
        return json.loads(completed.stdout)

    def wait(predicate, label):
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            state = call('snapshot')['payload']
            if predicate(state):
                checks.append(label)
                return state
            time.sleep(0.1)
        raise AssertionError(f'{label}: {state}')

    def visible(state, field='workspace'):
        return {w['output']: w[field] for w in state['workspaces'] if w['output']}

    def focused(state):
        return next(w['output'] for w in state['workspaces'] if w['active'])

    def select_monitor(index):
        call('click', str(POINTS[index]), '300')
        wait(lambda s: focused(s) == OUTPUTS[index], f'click focuses output {index + 1}')

    def key(gesture):
        call('key', gesture)

    def shot(label):
        time.sleep(0.35)
        return Path(call('screenshot', label)['screenshot'])

    def samples(path, index):
        origin, width = REGIONS[index]
        return subprocess.check_output(
            ['magick', str(path), '-crop', f'{width}x540+{origin}+40', '+repage',
             '-resize', '12x8!', '-depth', '8', 'rgb:-'], timeout=10)

    def color_change(before, after, index):
        pair = zip(samples(before, index), samples(after, index))
        return sum(abs(a - b) for a, b in pair) / (12 * 8 * 3)

    checks = []
    call('start', '--profile', 'debug', '--three-outputs', '--size', '2400x800',
         '--display', str(display), '--no-vnc', '--config', str(config_path))
    try:
        manifest = json.loads((directory / 'manifest.json').read_text())
        runtime = Path(manifest['runtime'])
        control, = runtime.glob('knave/desktop-wayland-*.sock')
        binary = manifest['binaries']['knave']['path']
        env = dict(os.environ, KNAVE_SOCKET=str(control))
        initial = dict(zip(OUTPUTS, (1, 2, 3)))
        wait(lambda s: visible(s) == initial, 'three outputs have distinct active workspace IDs')
        ready = runtime / 'shell-ready'
        deadline = time.monotonic() + 15
        markers = ('bar', 'bar-secondary', 'bar@2', 'wallpaper', 'wallpaper-secondary', 'wallpaper@2')
        while not all((ready / f'{marker}.ready').exists() for marker in markers):
            if time.monotonic() >= deadline:
                raise AssertionError(f'missing shell surfaces: {list(ready.iterdir())}')
            time.sleep(0.1)
        checks.append('all three outputs have a bar and wallpaper')

        for index, (output, color) in enumerate(zip(OUTPUTS, COLORS)):
            select_monitor(index)
            title = f'{mode} | Monitor {index + 1}'
            subprocess.run([binary, 'dispatch', 'exec', 'kitty', '--config', 'NONE',
                            '-o', f'background={color}', '--title', title, 'sleep', '180'],
                           check=True, env=env, capture_output=True, timeout=10)
            wait(lambda s: any(w['title'] == title and w['workspace'] == initial[output]
                               for w in s['windows']), f'window starts on output {index + 1}')

        select_monitor(0)
        call('record-start', mode)
        shot('initial')
        if mode == 'independent':
            key('Super_L+2')
            wait(lambda s: visible(s) == dict(zip(OUTPUTS, (4, 2, 3))),
                 'numbered shortcut switches only the focused output')
            shot('first-output-switch')
            key('Super_L+backslash')
            wait(lambda s: focused(s) == OUTPUTS[1], 'monitor shortcut focuses second output')
            key('Super_L+backslash')
            wait(lambda s: focused(s) == OUTPUTS[2], 'monitor shortcut reaches third output')
            key('Super_L+2')
            wait(lambda s: visible(s) == dict(zip(OUTPUTS, (4, 2, 6))),
                 'same number selects the third output workspace independently')
            shot('third-output-switch')
            call('click', '1735', '18')
            wait(lambda s: visible(s)[OUTPUTS[2]] == 3, 'third bar selects its first workspace')
            key('Super_L+Shift_L+backslash')
            wait(lambda s: focused(s) == OUTPUTS[0] and any(
                w['title'] == 'independent | Monitor 3' and w['workspace'] == 4 for w in s['windows']),
                 'move shortcut wraps from third to first output and follows the window')
            shot('window-moved')
        elif mode == 'independent_configured':
            key('Super_L+2')
            key('Super_L+Right')
            wait(lambda s: visible(s) == initial and focused(s) == OUTPUTS[0],
                 'first monitor stays on its single fixed workspace')
            select_monitor(1)
            key('Super_L+3')
            wait(lambda s: visible(s) == dict(zip(OUTPUTS, (1, 6, 3)))
                 and visible(s, 'number')[OUTPUTS[1]] == 3,
                 'second monitor selects local workspace 3 using its own count')
            shot('second-output-local-three')
            select_monitor(2)
            key('Super_L+2')
            wait(lambda s: visible(s) == dict(zip(OUTPUTS, (1, 6, 5))),
                 'third monitor selects its local workspace 2')
            key('Super_L+Right')
            wait(lambda s: visible(s) == dict(zip(OUTPUTS, (1, 6, 7)))
                 and visible(s, 'number')[OUTPUTS[2]] == 3,
                 'third monitor grows locally while the fixed monitors remain unchanged')
            shot('third-output-grows')
        elif mode == 'synchronized':
            key('Super_L+2')
            wait(lambda s: visible(s) == dict(zip(OUTPUTS, (4, 5, 6))),
                 'one numbered shortcut switches all three outputs')
            shot('all-output-switch')
            key('Super_L+1')
            wait(lambda s: visible(s) == initial, 'all outputs restore their own first workspace')
            shot('all-output-restored')
            select_monitor(2)
        else:
            key('Super_L+Right')
            wait(lambda s: visible(s) == initial and focused(s) == OUTPUTS[0],
                 'fixed one-workspace output cannot grow')
            key('Super_L+6')
            wait(lambda s: visible(s) == dict(zip(OUTPUTS, (1, 6, 3))) and focused(s) == OUTPUTS[1],
                 'global workspace 6 focuses its owner without changing other outputs')
            shot('workspace-six-on-second-output')
            select_monitor(2)
            key('Super_L+Right')
            wait(lambda s: visible(s)[OUTPUTS[2]] == 8, 'dynamic output visits its configured nonconsecutive workspace')
            key('Super_L+Right')
            wait(lambda s: visible(s) == dict(zip(OUTPUTS, (1, 6, 9))),
                 'dynamic output creates a globally numbered workspace locally')
            shot('third-output-grows')

        overview_index = 0 if mode == 'independent' else 2
        select_monitor(overview_index)
        before = shot('before-overview')
        key('Super_L')
        wait(lambda s: s['overview_visible'] and s['overview_layout']
             and s['overview_layout']['workspace'] == visible(s)[focused(s)],
             'Overview follows the focused monitor')
        deadline = time.monotonic() + 12
        for attempt in range(20):
            after = shot(f'overview-{attempt:02d}')
            deltas = [color_change(before, after, index) for index in range(3)]
            if deltas[overview_index] > 8 and all(delta < 3 for index, delta in enumerate(deltas)
                                                  if index != overview_index):
                checks.append('Overview visibly changes only the focused monitor')
                break
            if time.monotonic() >= deadline:
                raise AssertionError(f'Overview pixel changes by output: {deltas}, see {after}')
        else:
            raise AssertionError('Overview did not finish rendering')
        time.sleep(0.8)
        key('Escape')
        wait(lambda s: not s['overview_visible'], 'Escape closes Overview')
        video = call('record-stop')
        return {'checks': checks, 'video': video}
    finally:
        call('stop')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--run', type=Path, required=True)
    parser.add_argument('--display', type=int, default=184)
    parser.add_argument('--mode', choices=('independent', 'independent_configured', 'synchronized', 'globally_unique'))
    args = parser.parse_args()
    root = args.run.resolve()
    root.mkdir(parents=True)
    results = {}
    modes = (args.mode,) if args.mode else ('independent', 'independent_configured', 'synchronized', 'globally_unique')
    for mode in modes:
        results[mode] = run_mode(root, mode, args.display)
        (root / 'result.json').write_text(json.dumps(results, indent=2) + '\n')
    print(json.dumps(results, indent=2))


if __name__ == '__main__':
    main()
