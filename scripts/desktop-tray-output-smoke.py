#!/usr/bin/env python3
"""Verify tray menus open on the output whose bar was used.

Starts the harness with --two-outputs (main 'villain-output' 1280x800 at 0,0;
'villain-output-2' 960x600 at 1280,0), registers a real StatusNotifierItem
with an exported dbusmenu, and right-clicks its applet on each bar. The popup
must appear inside the output that owns the bar, leaving the other output
untouched. The test also covers Escape dismissal, outside-click dismissal,
reopening the same menu, and dispatching an exported menu action.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import time

import gi
gi.require_version('GdkPixbuf', '2.0')
from gi.repository import GdkPixbuf

HARNESS = Path(__file__).with_name('desktop-harness.py')
TRAY_SMOKE = Path(__file__).with_name('shell') / 'desktop-tray-smoke.py'
SIZE = '2240x800'
OUTPUTS = {0: (0, 0, 1280, 800), 1: (1280, 0, 960, 600)}
BAR_HEIGHT = 36
ICON_COLOR = (245, 60, 50)
ICON_ROW = 18


def load_tray_fixture():
    spec = importlib.util.spec_from_file_location('tray_failure_fixture', TRAY_SMOKE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--run', type=Path, required=True, help='new artifact directory')
    parser.add_argument('--profile', choices=('debug', 'release'), default='debug')
    parser.add_argument('--display', default='106')
    args = parser.parse_args()
    directory = args.run.resolve()
    command = [sys.executable, str(HARNESS), '--run', str(directory)]
    fixture_module = load_tray_fixture()
    layout_requests = []
    fixture_method = fixture_module.Fixture.method

    def record_layout(self, bus, sender, path, interface, name, params, reply):
        if name == 'GetLayout':
            layout_requests.append(params.unpack())
        return fixture_method(self, bus, sender, path, interface, name, params, reply)

    fixture_module.Fixture.method = record_layout
    checks = []
    started = False
    shots = 0

    def call(*values):
        return json.loads(subprocess.run(command + list(values), check=True, capture_output=True,
                                         text=True, timeout=90).stdout)

    def check(condition, label):
        if not condition:
            raise AssertionError(label)
        checks.append(label)

    def screenshot(name):
        nonlocal shots
        shots += 1
        return Path(call('screenshot', f'{shots:02d}-{name}')['screenshot'])

    def recorded(name, predicate, label, seconds=10):
        deadline = time.monotonic() + seconds
        while True:
            fixture_module.pump(0.1)
            path = screenshot(name)
            if predicate(path):
                checks.append(label)
                return path
            if time.monotonic() > deadline:
                raise AssertionError(f'{label}; see {path}')
            time.sleep(0.2)

    def frame(path, x, y, width, height):
        return subprocess.check_output(
            ['magick', str(path), '-crop', f'{width}x{height}+{x}+{y}', '+repage',
             '-depth', '8', 'rgb:-'], timeout=10)

    def below_bar(path, output):
        x, y, width, height = OUTPUTS[output]
        return frame(path, x, y + BAR_HEIGHT, width, height - BAR_HEIGHT)

    def menu_area(path, output):
        x, _, width, _ = OUTPUTS[output]
        return frame(path, x + width - 300, 40, 300, 400)

    def changed(left, right):
        return sum(a != b for a, b in zip(left, right))

    def wait_icons(path):
        image = GdkPixbuf.Pixbuf.new_from_file(str(path))
        data = image.get_pixels()
        stride = image.get_rowstride()
        channels = image.get_n_channels()
        xs = [x for x in range(image.get_width())
              if tuple(data[ICON_ROW * stride + x * channels:
                           ICON_ROW * stride + x * channels + 3]) == ICON_COLOR]
        groups = []
        for x in xs:
            if groups and x == groups[-1][1] + 1:
                groups[-1][1] = x
            else:
                groups.append([x, x])
        if len(groups) != 2:
            raise AssertionError(f'expected one tray applet on each bar, found {groups}')
        return [(low + high) // 2 for low, high in groups]

    def wait_session_environment():
        session = call('status')['processes']['session']

        def descendants(pid):
            try:
                children = [int(x) for x in
                            Path(f'/proc/{pid}/task/{pid}/children').read_text().split()]
            except OSError:
                return []
            return sum(([child, *descendants(child)] for child in children), [])

        for pid in [session, *descendants(session)]:
            try:
                env = dict(entry.decode().split('=', 1) for entry in
                           Path(f'/proc/{pid}/environ').read_bytes().split(b'\0') if b'=' in entry)
            except OSError:
                continue
            if 'DBUS_SESSION_BUS_ADDRESS' in env:
                return env
        raise AssertionError('session bus environment not found')

    def move_pointer(x, y):
        subprocess.run(['xdotool', 'mousemove', str(x), str(y)], check=True,
                       env=dict(os.environ, DISPLAY=f':{args.display}',
                                XAUTHORITY=str(directory / 'Xauthority')))
        fixture_module.pump(0.2)

    def open_menu(icon, output, label, base):
        layouts = len(layout_requests)
        call('click', str(icon), str(ICON_ROW), '--button', '3')
        fixture_module.wait(lambda: len(layout_requests) > layouts,
                            f'output {output} menu requests its layout')
        opened = recorded(f'open-{output}-{label}',
                          lambda path: changed(menu_area(path, output), menu_area(base, output)) > 800,
                          f'tray menu opens on output {output} ({label})')
        fixture_module.pump(0.3)
        return opened

    def menu_closed(path, output, base):
        return below_bar(path, output) == below_bar(base, output)

    try:
        call('start', '--profile', args.profile, '--display', args.display, '--size', SIZE,
             '--two-outputs', '--no-vnc')
        started = True
        manifest = json.loads((directory / 'manifest.json').read_text())
        check(manifest['two_outputs'] is True and manifest['size'] == SIZE,
              'harness manifest records the two-output layout')
        env = wait_session_environment()
        bus = fixture_module.connect(env['DBUS_SESSION_BUS_ADDRESS'])
        fixture = fixture_module.Fixture(env['DBUS_SESSION_BUS_ADDRESS'], 'Tray Output', ICON_COLOR)
        fixture_module.wait(
            lambda: len(fixture_module.invoke(
                bus, fixture_module.KDE, '/StatusNotifierWatcher',
                'org.freedesktop.DBus.Properties', 'Get', '(ss)',
                (fixture_module.KDE, 'RegisteredStatusNotifierItems'))[0]) == 1,
            'tray fixture registered')
        call('click', '640', '400')
        fixture_module.pump(0.5)
        baseline = screenshot('baseline')
        icons = wait_icons(baseline)
        check(icons[0] < OUTPUTS[1][0] and icons[1] >= OUTPUTS[1][0],
              f'fixture renders one applet on each bar: {icons}')
        call('record-start', 'tray-output')
        fixture_module.pump(0.5)

        for output in (1, 0):
            other = 1 - output
            move_pointer(icons[output], ICON_ROW)
            baseline = screenshot(f'baseline-{output}')
            opened = open_menu(icons[output], output, 'escape', baseline)
            check(below_bar(opened, other) == below_bar(baseline, other),
                  f'output {other} stays untouched while output {output} menu is open')
            check(changed(menu_area(opened, output), menu_area(baseline, output)) > 800,
                  f'output {output} menu occupies the bar-side popup area')
            call('key', 'Escape')
            fixture_module.pump(0.3)
            closed = recorded(f'closed-{output}-escape',
                              lambda path: menu_closed(path, output, baseline),
                              f'Escape closes the output {output} tray menu')
            check(below_bar(closed, other) == below_bar(baseline, other),
                  f'output {other} remains untouched after Escape on output {output}')

            opened = open_menu(icons[output], output, 'reopen', baseline)
            check(below_bar(opened, other) == below_bar(baseline, other),
                  f'reopened output {output} menu leaves output {other} untouched')
            if output == 1:
                # First exported row starts below the 44px panel top and 8px inset.
                call('click', str(OUTPUTS[1][0] + OUTPUTS[1][2] - 180), '68')
                fixture_module.wait(
                    lambda: any(action[0] == 'Event' and action[1][0] == 1
                                for action in fixture.actions),
                    'exported menu action dispatched')
                check(True, 'second-output menu action reaches the tray application')
                move_pointer(icons[1], ICON_ROW)
                recorded('closed-1-action',
                         lambda path: menu_closed(path, 1, baseline),
                         'dispatched action closes the second-output menu')
            else:
                call('click', '640', '400')
                fixture_module.pump(0.3)
                move_pointer(icons[0], ICON_ROW)
                recorded('closed-0-outside',
                         lambda path: menu_closed(path, 0, baseline),
                         'clicking outside closes the main-output tray menu')

        move_pointer(icons[1], ICON_ROW)
        baseline = screenshot('baseline-1-final')
        opened = open_menu(icons[1], 1, 'after-action', baseline)
        check(below_bar(opened, 0) == below_bar(baseline, 0),
              'reopening after a dispatched action keeps the main output untouched')
        call('key', 'Escape')
        fixture_module.pump(0.3)
        recorded('closed-1-final', lambda path: menu_closed(path, 1, baseline),
                 'final Escape closes the second-output menu')
        video = call('record-stop')
        report = {'passed': True, 'checks': checks, 'icons': icons, 'video': video,
                  'outputs': manifest.get('two_outputs'), 'manifest': str(directory / 'manifest.json')}
        (directory / 'tray-output-result.json').write_text(json.dumps(report, indent=2) + '\n')
        print(json.dumps(report, indent=2))
    except BaseException:
        print(json.dumps({'passed': False, 'checks': checks}, indent=2), file=sys.stderr)
        raise
    finally:
        if started:
            call('stop')


if __name__ == '__main__':
    main()
