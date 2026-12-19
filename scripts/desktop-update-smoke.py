#!/usr/bin/env python3
"""Exercise update checks and one-click updates on a private desktop.

A fake per-user install record, a file:// release site and a stub installer
stand in for the network. The run checks the offer notification, the Update
click, the installer's arguments, the progress and result notifications,
announce-once, and live enabling/disabling through a configuration reload.
pkexec (system installs) cannot run here. Run outside the sandbox with a
release or debug workspace build.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from gi.repository import Gio, GLib

HARNESS = Path(__file__).with_name('desktop-harness.py')
CONTROL = 'org.knave.Notifications'
# Banner geometry on the default 1280x800 desktop: the Update button.
UPDATE_BUTTON = (1097, 150)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--run', type=Path, required=True)
    parser.add_argument('--display', default='97')
    parser.add_argument('--vnc-port', default='5997')
    parser.add_argument('--profile', choices=('debug', 'release'), default='release')
    args = parser.parse_args()
    directory = args.run.resolve()
    fixtures = Path(tempfile.mkdtemp(prefix='knave-update-fixtures-'))
    command = ['python3', str(HARNESS), '--run', str(directory)]
    checks = []

    site = fixtures / 'site'
    (site / 'releases').mkdir(parents=True)
    (fixtures / 'record').write_text(
        'release=0.0.1\nchannel=stable\ndate=2026-12-19T19:45:24Z\nmode=user\n'
        'distro=arch\nsession=yes\ncomponents=knave\n')
    (site / 'releases' / 'stable').write_text('0.0.2\n')
    # The stub records its arguments and runs long enough to show progress.
    (site / 'install.sh').write_text(
        f'echo "$@" > {fixtures / "installer-args"}\nsleep 4\necho stub installed\n')
    env = dict(os.environ,
               KNAVE_UPDATE_RECORD=str(fixtures / 'record'),
               KNAVE_UPDATE_SITE_URL=f'file://{site}',
               KNAVE_UPDATE_INITIAL_DELAY='8', KNAVE_UPDATE_INTERVAL='3')

    def call(*values, check_env=None):
        result = subprocess.run(command + list(values), check=True, text=True, capture_output=True,
                                timeout=90, env=check_env or env)
        return json.loads(result.stdout)

    def check(condition, label):
        assert condition, label
        checks.append(label)

    def bus():
        session = call('status')['processes']['session']
        pid = next(p for p in descendants(session)
                   if Path(f'/proc/{p}/cmdline').read_bytes().rstrip(b'\0').endswith(b'session\0start'))
        for item in Path(f'/proc/{pid}/environ').read_bytes().split(b'\0'):
            if item.startswith(b'DBUS_SESSION_BUS_ADDRESS='):
                address = item.split(b'=', 1)[1].decode()
                return Gio.DBusConnection.new_for_address_sync(
                    address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
                    | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        raise AssertionError('session bus address not found')

    def notifications(connection):
        reply = connection.call_sync(CONTROL, '/org/knave/Notifications', CONTROL, 'Snapshot', None,
                                     None, Gio.DBusCallFlags.NO_AUTO_START, 3000, None)
        return json.loads(reply.unpack()[0])['notifications']

    def wait(predicate, label, seconds=30):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            try:
                value = predicate()
            except GLib.Error:
                value = None
            if value:
                return value
            time.sleep(0.2)
        raise AssertionError(f'timed out: {label}')

    def offers(connection, version):
        return [n for n in notifications(connection) if n['summary'] == f'Knave {version} is available']

    started = False
    try:
        call('start', '--display', args.display, '--vnc-port', args.vnc_port, '--profile', args.profile)
        started = True
        connection = bus()
        check(not [n for n in notifications(connection) if 'available' in n['summary']],
              'no update is announced before the first check')
        call('record-start', 'update-demo')
        offer = wait(lambda: next((n for n in offers(connection, '0.0.2') if n['banner']), None),
                     'the offer banner')
        check(offer['actions'] == [{'key': 'update', 'label': 'Update'}],
              'the offer carries exactly one Update action')
        call('screenshot', 'offer-banner')
        call('click', *map(str, UPDATE_BUTTON))
        wait(lambda: [n for n in notifications(connection) if n['summary'] == 'Updating Knave…'],
             'the progress notification', 10)
        call('screenshot', 'updating')
        check(True, 'clicking Update shows "Updating Knave…"')
        done = wait(lambda: [n for n in notifications(connection)
                             if n['summary'] == 'Knave 0.0.2 installed — log out and back in to finish'],
                    'the result notification')
        check(not [n for n in notifications(connection) if n['summary'] == 'Updating Knave…'],
              'the result replaces the progress notification')
        call('screenshot', 'installed')
        arguments = (fixtures / 'installer-args').read_text().strip()
        check(arguments == '--user --yes --stable', f'the installer ran as `{arguments}`')
        state = (directory / 'state' / 'knave' / 'updates').read_text().strip()
        check(state == '0.0.2', 'the announced version is stored in the state directory')

        # The stub does not change the record, so each 3 s check still finds 0.0.2.
        time.sleep(10)
        check(len(offers(connection, '0.0.2')) == 0 and
              sum('is available' in n['summary'] for n in notifications(connection)) == 0,
              'repeated checks do not announce 0.0.2 again')

        # A reload turns checks off, and on again, without a restart.
        config = directory / 'config.toml'
        original = config.read_text()
        config.write_text(original + '\n"updates" = {"check" = false}\n')
        time.sleep(3)
        (site / 'releases' / 'stable').write_text('0.0.3\n')
        time.sleep(10)
        check(not offers(connection, '0.0.3'), 'checks stay off after check = false is reloaded')
        config.write_text(re.sub(r'\n"updates" = .*\n', '\n', config.read_text()))
        offer3 = wait(lambda: offers(connection, '0.0.3'), 'the offer after re-enabling', 60)
        check(bool(offer3), 're-enabling checks announces the newer release (0.0.3)')
        call('screenshot', 'reenabled')
        time.sleep(1)
        video = call('record-stop')
        report = {'passed': True, 'checks': checks, **video}
        (directory / 'update-smoke-result.json').write_text(json.dumps(report, indent=2) + '\n')
        print(json.dumps(report, indent=2))
    finally:
        if started:
            call('stop')
        shutil.rmtree(fixtures, ignore_errors=True)


def descendants(pid):
    output = subprocess.run(['pgrep', '-P', str(pid)], capture_output=True, text=True).stdout.split()
    for child in map(int, output):
        yield child
        yield from descendants(child)


if __name__ == '__main__':
    try:
        main()
    except subprocess.CalledProcessError as error:
        print(error.stderr, end='')
        raise SystemExit(error.returncode)
