#!/usr/bin/env python3
"""Verify independent workspace switches on two private nested outputs.

Starts the harness with --two-outputs (main 'villain-output' 1280x800 at 0,0;
'villain-output-2' 960x600 at 1280,0, scale 1), opens colored Kitty windows,
switches workspaces with real X key/pointer input and asserts that the
untouched output keeps rendering its workspace. Overview must follow the
keyboard-focused output: it dims only that output, launches a searched private
fixture application onto that output's workspace, and reopens on the other
output without disturbing the first.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

HARNESS = Path(__file__).with_name('desktop-harness.py')
SIZE = '2240x800'
OUTPUTS = {'villain-output': (0, 0, 1280, 800), 'villain-output-2': (1280, 0, 960, 600)}
# Interior probes avoid bars, borders, terminal text/cursor and pointer positions.
PROBE = {1: (580, 440, 120, 120), 2: (1700, 330, 120, 120)}
CLICK = {1: (1100, 160), 2: (2100, 160)}
COLORS = {1: (28, 65, 100), 2: (110, 45, 65), 3: (35, 100, 65), 4: (122, 79, 25)}
# Output content below each 36px bar; the bars are excluded because their clocks may tick.
REGION = {1: (0, 36, 1280, 764), 2: (1280, 36, 960, 564)}
# Overview search field on the 960x600 output (overview/view.rs: x=120, y=60, 556x54).
SEARCH_RIGHT = (1280 + 300, 87)
FIXTURE_NAME = 'Knave Overview Fixture'
FIXTURE_APP_ID = 'knave-overview-fixture'
# Private catalog entry in the run's XDG_DATA_HOME; the class makes its window identifiable.
FIXTURE_ENTRY = f"""[Desktop Entry]
Type=Application
Name={FIXTURE_NAME}
Exec=kitty --config NONE -o confirm_os_window_close=0 --class {FIXTURE_APP_ID} sleep 180
Terminal=false
"""


def parse_outputs(text):
    outputs = {}
    for block in re.split(r'^interface: ', text, flags=re.M):
        if not block.startswith("'wl_output'"):
            continue
        name = re.search(r'^\s+name: (\S+)', block, re.M)
        origin = re.search(r'^\s+x: (-?\d+), y: (-?\d+), scale: (\d+)', block, re.M)
        mode = re.search(r'width: (\d+) px, height: (\d+) px, refresh: [^\n]*\n\s*flags:[^\n]*current', block)
        if name and origin and mode:
            outputs[name.group(1).strip("'")] = dict(x=int(origin.group(1)), y=int(origin.group(2)),
                                          scale=int(origin.group(3)),
                                          width=int(mode.group(1)), height=int(mode.group(2)))
    return outputs


def is_compositor(proc, runtime):
    try:
        return (b'--internal\x00compositor' in (proc / 'cmdline').read_bytes()
                and ('XDG_RUNTIME_DIR=' + runtime).encode() + b'\0' in (proc / 'environ').read_bytes())
    except OSError:
        return False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--run', type=Path, required=True, help='new artifact directory')
    parser.add_argument('--profile', choices=('debug', 'release'), default='debug')
    parser.add_argument('--display', default='107')
    args = parser.parse_args()
    directory = args.run.resolve()
    command = [sys.executable, str(HARNESS), '--run', str(directory)]
    checks, shots = [], 0

    def call(*values):
        return json.loads(subprocess.run(command + list(values), check=True, capture_output=True,
                                         text=True, timeout=90).stdout)

    def check(condition, label):
        if not condition:
            raise AssertionError(label)
        checks.append(label)

    def snapshot():
        return call('snapshot')['payload']

    def wait(predicate, label, seconds=15):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            state = snapshot()
            if predicate(state):
                return state
            time.sleep(0.1)
        raise AssertionError(f'timed out: {label}')

    def active(state):
        return [w['workspace'] for w in state['workspaces'] if w['active']]

    def displayed(state):
        return {w['output']: w['workspace'] for w in state['workspaces'] if w['output']}

    def focus_workspace(number, label):
        state = wait(lambda s: active(s) == [number], label)
        checks.append(label)
        return state

    def screenshot(name):
        nonlocal shots
        shots += 1
        return Path(call('screenshot', f'{shots:02d}-{name}')['screenshot'])

    def crop(path, output):
        x, y, w, h = PROBE[output]
        return subprocess.check_output(['magick', str(path), '-crop', f'{w}x{h}+{x}+{y}', '+repage',
                                        '-depth', '8', 'rgb:-'], timeout=10)

    def region(path, output):
        x, y, w, h = REGION[output]
        return subprocess.check_output(['magick', str(path), '-crop', f'{w}x{h}+{x}+{y}', '+repage',
                                        '-depth', '8', 'rgb:-'], timeout=10)

    def panel_pixels(path, output):
        x, _, width, _ = REGION[output]
        return subprocess.check_output(['magick', str(path), '-crop', f'100x100+{x + width - 180}+64',
                                        '+repage', '-depth', '8', 'rgb:-'], timeout=10)

    def bar_workspace_fill(path, output, workspace):
        # The first two buttons occupy x=46..67 and x=71..92. Sample away from the label.
        x = REGION[output][0] + 50 + 25 * (workspace - 1)
        return subprocess.check_output(['magick', str(path), '-format', f'%[pixel:p{{{x},11}}]',
                                        'info:'], timeout=10)

    def dimmed(path, reference, output, fraction=0.15):
        # The overview backdrop darkens uncovered scene pixels; shell UI and previews cover the rest.
        now, before = region(path, output), region(reference, output)
        samples = darker = 0
        for i in range(0, len(before) - 2, 3 * 53):
            if sum(before[i:i + 3]) < 72:
                continue
            samples += 1
            darker += all(now[i + c] <= 0.75 * before[i + c] + 4 for c in range(3))
        return samples > 0 and darker >= fraction * samples

    def uniform(data, color, tolerance=8):
        return all(abs(data[i + c] - color[c]) <= tolerance
                   for i in range(0, len(data), 3 * 97) for c in range(3))

    def wait_pixels(name, predicate, label, seconds=10):
        deadline = time.monotonic() + seconds
        while True:
            path = screenshot(name)
            if predicate(path):
                checks.append(label)
                return path
            if time.monotonic() > deadline:
                raise AssertionError(f'{label}; see {path}')
            time.sleep(0.2)

    def key(*keys):
        call('key', *keys)

    def click(output):
        call('click', *map(str, CLICK[output]))

    def focus_next_monitor():
        subprocess.run([binary, 'dispatch', 'focus-next-monitor'], env=env, check=True,
                       capture_output=True, timeout=15)

    def terminal(workspace, output):
        before = {w['id'] for w in snapshot()['windows']}
        color = '#{:02x}{:02x}{:02x}'.format(*COLORS[workspace])
        subprocess.run(
            [binary, 'dispatch', 'exec', 'kitty', '--config', 'NONE',
             '-o', f'background={color}', '--title', f'Workspace {workspace} on output {output}',
             'sh', '-c', 'printf "Workspace %s on output %s\\n" "$1" "$2"; exec sleep 180',
             'knave-smoke', str(workspace), str(output)],
            env=env, check=True, capture_output=True, timeout=15,
        )
        state = wait(lambda s: any(w['id'] not in before and w['app_id'] == 'kitty' and w['focused']
                                   and w['workspace'] == workspace for w in s['windows']),
                     f'Kitty opens on workspace {workspace}')
        wait_pixels(f'workspace-{workspace}-color', lambda p: uniform(crop(p, output), COLORS[workspace]),
                    f'workspace {workspace} color fills output {output}')
        return state

    started, runtime = False, None
    try:
        start = ['start', '--profile', args.profile, '--display', args.display, '--size', SIZE,
                 '--no-vnc', '--two-outputs']
        call(*start)
        started = True
        manifest = json.loads((directory / 'manifest.json').read_text())
        applications = directory / 'data' / 'applications'
        applications.mkdir(mode=0o700)
        partial = applications / f'.{FIXTURE_APP_ID}.desktop.tmp'
        partial.write_text(FIXTURE_ENTRY)
        partial.rename(applications / f'{FIXTURE_APP_ID}.desktop')
        check(manifest['two_outputs'] is True and manifest['size'] == SIZE, 'harness manifest records two-output layout')
        runtime = Path(manifest['runtime'])
        sockets = [p for p in runtime.glob('wayland-*') if p.is_socket()]
        check(len(sockets) == 1, 'one private Wayland client socket')
        binary = manifest['binaries']['knave']['path']
        control = runtime / 'knave' / f'desktop-{sockets[0].name}.sock'
        env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), WAYLAND_DISPLAY=sockets[0].name,
                   KNAVE_SOCKET=str(control))
        env.pop('DISPLAY', None)
        info = subprocess.run(['wayland-info'], env=env, check=True, capture_output=True,
                              text=True, timeout=15).stdout
        (directory / 'wayland-info.txt').write_text(info)
        advertised = parse_outputs(info)
        expected = {name: dict(x=x, y=y, width=w, height=h, scale=1)
                    for name, (x, y, w, h) in OUTPUTS.items()}
        check(advertised == expected, f'wayland-info advertises two distinct outputs: {advertised}')

        compositor = next(p for p in Path('/proc').iterdir()
                          if p.name.isdigit() and is_compositor(p, str(runtime)))

        def resources():
            status = dict(line.split(':', 1) for line in (compositor / 'status').read_text().splitlines())
            stat = (compositor / 'stat').read_text().rsplit(')', 1)[1].split()
            return {
                'cpu_ticks': int(stat[11]) + int(stat[12]),
                'main_thread_voluntary_switches': int(status['voluntary_ctxt_switches']),
                'rss_kib': int(status['VmRSS'].split()[0]),
                'threads': int(status['Threads']),
                'fds': len(list((compositor / 'fd').iterdir())),
                'child_processes': len((compositor / 'task' / compositor.name / 'children').read_text().split()),
            }

        ready = runtime / 'shell-ready'
        shell_markers = ('bar', 'bar-secondary', 'wallpaper', 'wallpaper-secondary')
        deadline = time.monotonic() + 15
        while not all((ready / f'{role}.ready').is_file() for role in shell_markers):
            if time.monotonic() > deadline:
                raise AssertionError('both bars and wallpapers must acknowledge readiness')
            time.sleep(0.1)
        checks.append('both bars and wallpapers acknowledge readiness')

        state = snapshot()
        numbers = sorted(w['workspace'] for w in state['workspaces'])
        check({1, 2} <= set(numbers), f'initial workspaces include 1 and 2: {numbers}')
        focus_workspace(1, 'main output starts keyboard-focused on workspace 1')
        check(all(w['owner'] == list(OUTPUTS)[(w['workspace'] - 1) % 2]
                  and w['number'] == (w['workspace'] + 1) // 2 for w in state['workspaces']),
              'hidden and shown workspaces have stable owners and local numbers')
        def has_wallpaper(path, output):
            pixels = crop(path, output)
            return len({pixels[i:i+3] for i in range(0, len(pixels), 3 * 97)}) > 10

        bare = wait_pixels('both-wallpapers', lambda p: all(has_wallpaper(p, i) for i in PROBE),
                           'both empty outputs show the theme wallpaper')
        call('record-start', 'multi-output-workspaces')
        time.sleep(0.9)
        closed_panels = {output: panel_pixels(bare, output) for output in REGION}
        for panel, inset in (('quick-settings', 32), ('notification-center', 76)):
            for output in (2, 1):
                other = 3 - output
                x, _, width, _ = REGION[output]
                call('click', str(x + width - inset), '18')
                wait_pixels(f'{panel}-{output}',
                            lambda shot: panel_pixels(shot, output) != closed_panels[output]
                            and panel_pixels(shot, other) == closed_panels[other],
                            f'{panel} opens only on output {output} from its bar')
                key('Escape')
                wait_pixels(f'{panel}-{output}-closed',
                            lambda shot: all(panel_pixels(shot, i) == closed_panels[i] for i in REGION),
                            f'Escape closes {panel} on output {output}')
        terminal(1, 1)
        click(2)
        focus_workspace(2, 'pointer click focuses second output workspace 2')
        terminal(2, 2)
        baseline = screenshot('baseline')
        check(uniform(crop(baseline, 1), COLORS[1]) and uniform(crop(baseline, 2), COLORS[2]),
              'both outputs show their own workspace simultaneously')
        highlight = bar_workspace_fill(baseline, 2, 1)

        def independent_highlights(path):
            return all(bar_workspace_fill(path, output, 1) == highlight
                       and bar_workspace_fill(path, output, 2) != highlight
                       for output in PROBE)

        wait_pixels('right-focused-bar-highlights', independent_highlights,
                    'both bars highlight their local workspace 1 while the right has focus')
        idle_start = resources()
        time.sleep(2)
        resources_before = resources()

        key('Super_L+1')
        focus_workspace(2, 'Super+1 remains on the right output when it has focus')
        focus_next_monitor()
        focus_workspace(1, 'the monitor shortcut focuses the already visible main workspace')
        wait_pixels('focus-existing', lambda p: all(crop(p, i) == crop(baseline, i) for i in PROBE),
                    'focusing another output leaves both workspaces in place')
        # Main output: 1 -> 3 -> 1 while output 2 stays on workspace 2.
        click(1)
        focus_workspace(1, 'pointer click returns focus to main output')
        key('Super_L+Right')
        mid = screenshot('main-switch-immediate')
        check(crop(mid, 2) == crop(baseline, 2), 'output 2 unchanged during main-output switch')
        focus_workspace(3, 'Super+Right advances to local workspace 2 on output 1')
        wait_pixels('main-shows-3', lambda p: not uniform(crop(p, 1), COLORS[1]) and crop(p, 2) == crop(baseline, 2),
                    'main output leaves workspace 1; output 2 still shows workspace 2')
        terminal(3, 1)
        shot = screenshot('main-on-3')
        check(crop(shot, 2) == crop(baseline, 2), 'workspace 2 window remains visible on output 2')
        time.sleep(0.65)
        key('Super_L+1')
        focus_workspace(1, 'Super+1 returns main output to workspace 1')
        wait_pixels('main-back-1', lambda p: crop(p, 1) == crop(baseline, 1) and crop(p, 2) == crop(baseline, 2),
                    'main output restores workspace 1 pixels; output 2 untouched')

        # Second output: 2 -> 4 -> 2 while the main output stays on workspace 1.
        click(2)
        focus_workspace(2, 'pointer click focuses output 2 workspace 2')
        key('Super_L+2')
        mid = screenshot('second-switch-immediate')
        check(crop(mid, 1) == crop(baseline, 1), 'main output unchanged during output-2 switch')
        focus_workspace(4, 'Super+2 activates local workspace 2 on output 2')
        wait_pixels('second-shows-4', lambda p: crop(p, 2) == crop(bare, 2) and crop(p, 1) == crop(baseline, 1),
                    'empty workspace 4 shows wallpaper; main output still shows workspace 1')
        terminal(4, 2)
        key('Super_L+grave')
        focus_workspace(2, 'right-output workspace history returns to its own workspace 1')
        key('Super_L+grave')
        focus_workspace(4, 'right-output workspace history toggles back to its own workspace 2')
        shot = screenshot('second-on-4')
        check(crop(shot, 1) == crop(baseline, 1), 'workspace 1 window remains visible on the main output')
        time.sleep(0.65)
        call('click', str(1280 + 55), '18')
        focus_workspace(2, 'clicking local workspace 1 in the right-hand bar returns to global workspace 2')
        wait_pixels('second-back-2', lambda p: crop(p, 1) == crop(baseline, 1) and crop(p, 2) == crop(baseline, 2),
                    'output 2 restores workspace 2 pixels; main output untouched')

        # Overview follows the keyboard-focused output.
        def overview_on(workspace, width, height, label):
            state = wait(lambda s: s['overview_visible']
                         and (s['overview_layout'] or {}).get('workspace') == workspace,
                         f'Overview opens for workspace {workspace}')
            layout = state['overview_layout']
            check(displayed(state) == {'villain-output': 1, 'villain-output-2': 2},
                  f'{label} Overview preserves both displayed workspace assignments: {displayed(state)}')
            check((layout['width'], layout['height']) == (width, height),
                  f'{label} Overview layout uses output-local {width}x{height}: {layout["width"]}x{layout["height"]}')
            expected = {w['id'] for w in state['windows'] if w['workspace'] == workspace and not w['minimized']}
            placed = {w['id']: (w['x'], w['y']) for w in layout['windows']}
            check(set(placed) == expected and all(0 <= x < width and 0 <= y < height for x, y in placed.values()),
                  f'{label} Overview layout lists workspace {workspace} windows in output-local coordinates: {placed}')
            return state

        def settled(name):
            wait_pixels(name, lambda p: all(crop(p, i) == crop(baseline, i) for i in PROBE),
                        f'both outputs show their workspaces before {name}')
            # Let unfocused terminal cursors finish redrawing before exact region comparisons.
            time.sleep(0.4)
            return screenshot(f'{name}-settled')

        focus_next_monitor()
        focus_workspace(1, 'monitor shortcut moves keyboard focus to the main output before Overview')
        focus_next_monitor()
        focus_workspace(2, 'monitor shortcut moves keyboard focus to the right output')
        closed = settled('right-overview')
        key('Super_L')
        overview_on(2, 960, 600, 'right-output')
        wait_pixels('overview-right', lambda p: dimmed(p, closed, 2) and region(p, 1) == region(closed, 1),
                    'Super opens Overview dimming only the right output; main output region unchanged')
        # The centered strip has three local cards after workspaces 1 and 2 are populated.
        call('click', str(1280 + 480), '164')
        state = wait(lambda s: s['overview_visible'] and active(s) == [4]
                     and (s['overview_layout'] or {}).get('workspace') == 4,
                     'second Overview card selects right local workspace 2')
        check(displayed(state) == {'villain-output': 1, 'villain-output-2': 4},
              'right Overview selects local workspace 2 and leaves the left workspace in place')
        call('click', str(1280 + 338), '164')
        overview_on(2, 960, 600, 'right-output after selecting local workspace 1')
        wait_pixels('overview-right-card-switch', lambda p: region(p, 1) == region(closed, 1),
                    'clicking both right Overview cards leaves the left output pixels unchanged')
        call('click', *map(str, SEARCH_RIGHT))
        call('type', FIXTURE_NAME)
        # The catalog loads asynchronously on the first query.
        time.sleep(1)
        shot = screenshot('overview-right-search')
        state = snapshot()
        check(state['overview_visible'] and state['overview_layout']['workspace'] == 2,
              'right-output Overview stays open while typing a launcher search')
        check(region(shot, 1) == region(closed, 1), 'launcher search leaves main output region unchanged')
        before = {w['id'] for w in state['windows']}
        key('Return')
        state = wait(lambda s: not s['overview_visible'] and active(s) == [2]
                     and any(w['id'] not in before and w['app_id'] == FIXTURE_APP_ID and w['focused']
                             and w['workspace'] == 2 for w in s['windows']),
                     'launched fixture maps on right workspace 2')
        checks.append('launcher Return launches the searched fixture on right workspace 2 and closes Overview')
        wait_pixels('fixture-right', lambda p: crop(p, 1) == crop(baseline, 1) and region(p, 1) == region(closed, 1),
                    'fixture launch leaves the main output region unchanged')
        key('Super_L+q')
        wait(lambda s: not any(w['app_id'] == FIXTURE_APP_ID for w in s['windows']) and active(s) == [2],
             'Super+Q closes the fixture')
        checks.append('Super+Q closes the fixture and keeps focus on workspace 2')

        click(1)
        focus_workspace(1, 'pointer click focuses the main output for Overview')
        closed = settled('left-overview')
        key('Super_L')
        overview_on(1, 1280, 800, 'main-output')
        wait_pixels('overview-left', lambda p: dimmed(p, closed, 1) and region(p, 2) == region(closed, 2),
                    'reopened Overview dims only the main output; right output region unchanged')
        wait_pixels('left-overview-bar-highlights', independent_highlights,
                    'bars still highlight left workspace 1 and right workspace 2 with Overview open on the left')
        state = snapshot()
        check(sorted((w['workspace'], w['minimized']) for w in state['windows'] if w['workspace'] == 2) == [(2, False)],
              'right workspace 2 keeps only its Kitty window while main Overview is open')
        focus_next_monitor()
        key('Super_L')
        overview_on(2, 960, 600, 'right-output after rapid switch')
        wait_pixels('overview-right-reopened',
                    lambda p: dimmed(p, closed, 2) and crop(p, 1) == crop(baseline, 1),
                    'switching outputs and immediately reopening moves the visible Overview')
        key('Escape')
        wait(lambda s: not s['overview_visible'] and active(s) == [2], 'Escape closes right-output Overview')
        checks.append('Escape closes right-output Overview and keeps focus on workspace 2')
        wait_pixels('overview-right-closed', lambda p: all(crop(p, i) == crop(baseline, i) for i in PROBE),
                    'both workspace images are restored after closing Overview')
        time.sleep(0.8)
        video = call('record-stop')

        state = snapshot()
        kitty = sorted((w['workspace'], w['minimized']) for w in state['windows'] if w['app_id'] == 'kitty')
        check(kitty == [(1, False), (2, False), (3, False), (4, False)], f'snapshot keeps one unminimized Kitty per workspace: {kitty}')
        check(active(state) == [2], 'snapshot active flag follows keyboard-focused workspace')
        resources_after = resources()
        for _ in range(12):
            key('Super_L+2', 'Super_L+1')
        focus_workspace(2, 'repeated switching returns keyboard focus to workspace 2')
        wait_pixels('after-repeat', lambda p: all(crop(p, i) == crop(baseline, i) for i in PROBE),
                    'both output images are restored after repeated switches')
        resources_stress = resources()
        check(resources_stress['threads'] == resources_after['threads'],
              f'repeated switches keep the compositor thread count stable '
              f'({resources_after["threads"]} before, {resources_stress["threads"]} after)')
        check(resources_stress['fds'] <= resources_after['fds'], 'repeated switches do not retain descriptors')
        check(resources_stress['child_processes'] == resources_after['child_processes'],
              'repeated switches do not spawn processes')
        report = {'passed': True, 'checks': checks, 'outputs': advertised, 'video': video,
                  'resources': {'idle_start': idle_start, 'idle_end': resources_before,
                                'after_demo': resources_after, 'after_repeated_switches': resources_stress},
                  'manifest': str(directory / 'manifest.json')}
        (directory / 'multi-output-result.json').write_text(json.dumps(report, indent=2) + '\n')
        print(json.dumps(report, indent=2))
    except BaseException:
        print(json.dumps({'passed': False, 'checks': checks}, indent=2), file=sys.stderr)
        raise
    finally:
        if started:
            # Stopping finalizes any running recording and kills the session's process groups.
            call('stop')


if __name__ == '__main__':
    main()
