#!/usr/bin/env python3
"""Exercise native quick settings against a frozen desktop and isolated system services."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import time
import tomllib
from gi.repository import Gio, GLib

CONTROL='org.knave.QuickSettings'
ADAPTER = r'''#!/usr/bin/python3
import fcntl,json,sys
from pathlib import Path
name=Path(sys.argv[0]).name
args=sys.argv[1:]
root=Path(sys.argv[0]).parent
with (root/'lock').open('a') as lock:
 fcntl.flock(lock,fcntl.LOCK_EX)
 path=root/'state.json'
 s=json.loads(path.read_text())
 result=''
 if name=='wpctl':
  key='input' if 'SOURCE' in args[1] else 'output'
  if args[0]=='get-volume':result='Volume: %.2f%s'%(s[key]/100,' [MUTED]' if s[key+'_mute'] else '')
  elif args[0]=='set-volume':s[key]=int(args[2].rstrip('%'))
  elif args[0]=='set-mute':s[key+'_mute']=args[2]=='1'
 elif name=='brightnessctl':
  if args==['-m']:result='panel,backlight,800,%s%%,1000'%s['brightness']
  else:s['brightness']=int(args[-1].rstrip('%'))
 elif name in ['pavucontrol','nm-connection-editor']:
  (root/(name+'.launched')).write_text('launched')
 else:raise RuntimeError(name)
 path.write_text(json.dumps(s))
 print(result)
'''


def wait(predicate, label, seconds=15):
    end=time.monotonic()+seconds
    while time.monotonic()<end:
        try:
            value=predicate()
            if value:return value
        except GLib.Error:
            pass
        time.sleep(.1)
    raise AssertionError(label)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bundle',type=Path)
    parser.add_argument('--profile',choices=['debug','release'],default='debug')
    parser.add_argument('--run',type=Path,required=True)
    parser.add_argument('--display',default='98')
    args=parser.parse_args()
    directory=args.run.resolve()
    fixture=directory.with_name(directory.name+'-adapters')
    fixture.mkdir(parents=True)
    (fixture/'state.json').write_text(json.dumps(dict(ethernet=True,wifi=True,output=65,input=40,output_mute=False,input_mute=False,brightness=80,bluetooth=False,profile='balanced')))
    for tool in ['wpctl','brightnessctl','pavucontrol','nm-connection-editor']:
        path=fixture/tool
        path.write_text(ADAPTER)
        path.chmod(0o755)
    spec=importlib.util.spec_from_file_location('quick_settings_harness',Path(__file__).with_name('desktop-harness.py'))
    harness=importlib.util.module_from_spec(spec)
    spec.loader.exec_module(harness)
    def call(op,*values):return harness.request(directory,op,list(values))
    checks=[]
    def check(condition,label):
        if not condition:raise AssertionError(label)
        checks.append(label)
    def sample(pid):
        base=Path('/proc')/str(pid)
        fields=(base/'stat').read_text().split(') ',1)[1].split()
        status=dict(line.split(':',1) for line in (base/'status').read_text().splitlines() if ':' in line)
        return dict(ticks=int(fields[11])+int(fields[12]),rss_kib=int(status['VmRSS'].split()[0]),threads=int(status['Threads']),fds=len(list((base/'fd').iterdir())),switches=int(status['voluntary_ctxt_switches'])+int(status['nonvoluntary_ctxt_switches']),at=time.monotonic())
    started=False
    daemon=None
    services=None
    media=None
    try:
        env=dict(os.environ,PATH=str(fixture)+':'+os.environ.get('PATH','/usr/bin'))
        daemon=subprocess.Popen(['dbus-daemon','--session','--nofork','--print-address=1'],
                                stdout=subprocess.PIPE,text=True)
        env['DBUS_SYSTEM_BUS_ADDRESS']=daemon.stdout.readline().strip()
        services=subprocess.Popen(['python3',str(Path(__file__).with_name('fixtures')/'quick-settings-bus.py'),str(fixture)],env=env)
        wait(lambda:(fixture/'ready').exists(),'private D-Bus system fixture')
        start=['python3',str(Path(__file__).with_name('desktop-harness.py')),'--run',str(directory),
               'start','--profile',args.profile,'--display',args.display,'--no-vnc']
        if args.bundle:
            start.extend(['--bundle',str(args.bundle.resolve())])
        subprocess.run(start,env=env,check=True,timeout=120)
        started=True
        processes=call('status')['processes']
        pid=processes['session']
        def session_address():
            children=Path(f'/proc/{pid}/task/{pid}/children').read_text().split()
            for candidate in [str(pid),*children]:
                try:
                    raw=Path(f'/proc/{candidate}/environ').read_bytes().split(b'\0')
                except FileNotFoundError:
                    continue
                addresses=[entry.split(b'=',1)[1].decode() for entry in raw if entry.startswith(b'DBUS_SESSION_BUS_ADDRESS=')]
                if addresses:
                    return addresses[0]
        address=wait(session_address,'private desktop session bus')
        media_env=dict(env,DBUS_SESSION_BUS_ADDRESS=address)
        media=subprocess.Popen(['python3',str(Path(__file__).with_name('fixtures')/'quick-settings-bus.py'),
                                str(fixture),'--media'],env=media_env)
        wait(lambda:(fixture/'media-ready').exists(),'private MPRIS test player')
        session=pid
        bus=Gio.DBusConnection.new_for_address_sync(address,Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT|Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,None,None)
        def invoke(method,args=()):return bus.call_sync(CONTROL,'/org/knave/QuickSettings',CONTROL,method,GLib.Variant('(s)',args) if args else None,None,Gio.DBusCallFlags.NO_AUTO_START,15000,None).unpack()
        def state():return json.loads(invoke('Snapshot')[0])
        def command(action,**values):
            deadline=time.monotonic()+15
            while True:
                try:
                    return invoke('Command',(json.dumps(dict(action=action,**values)),))
                except GLib.Error as error:
                    if 'A system action is still in progress' not in str(error) or time.monotonic()>=deadline:
                        raise
                    time.sleep(.1)
        wait(lambda:state(),'service is available')
        children=[int(p) for p in Path(f'/proc/{session}/task/{session}/children').read_text().split()]
        def samples():return {str(pid):sample(pid) for pid in [session]+children if Path(f'/proc/{pid}').exists()}
        resources={'idle_before':samples()}
        time.sleep(3)
        resources['idle_after']=samples()
        call('record-start','quick-settings-demo')
        call('click',1248,18,1)
        wait(lambda: (snapshot := state())['open'] and snapshot['output'] and snapshot['input'],
             'bar opens populated quick settings')
        check(state()['network']['ethernet']=='enpTest','Network prefers connected Ethernet')
        check(state()['output']['percent']==65 and state()['input']['percent']==40,'independent output and microphone state')
        time.sleep(.4)
        call('screenshot','quick-settings-main')
        # Mouse targets are verified against the native 1280x800 scene screenshots.
        # Service assertions below cover adapters without touching host hardware.
        command('set-volume',input=False,percent=72)
        command('set-mute',input=True,muted=True)
        check(state()['output']['percent']==72 and state()['input']['muted'],'volume and microphone commands reach isolated adapters')
        command('disconnect-ethernet')
        check(state()['network']['ethernet'] is None and state()['network']['wireless']=='Home','Wi-Fi fallback after Ethernet disconnect')
        command('connect',uuid='11111111-1111-1111-1111-111111111111')
        check(state()['network']['ethernet']=='enpTest','Ethernet restores preferred connection')
        command('set-wifi',enabled=False)
        check(not state()['network']['wifi'],'Wi-Fi radio control')
        command('set-wifi',enabled=True)
        check(any(ap['name']=='Studio Guest' for ap in state()['network']['access_points']),
              'nearby Wi-Fi is populated over D-Bus')
        command('scan-wifi')
        check((fixture/'wifi-scan').exists(),'Wi-Fi requests a scan')
        guest=next(ap for ap in state()['network']['access_points'] if ap['name']=='Studio Guest')
        command('connect-open',path=guest['path'])
        check(state()['network']['wireless']=='Studio Guest','open Wi-Fi activation')
        command('disconnect-wifi')
        check(state()['network']['wireless'] is None,'Wi-Fi disconnect')
        home=next(profile for profile in state()['network']['connections'] if profile['name']=='Home')
        command('connect',uuid=home['uuid'])
        wait(lambda:state()['wifi_password_prompt']=='Home','NetworkManager asks the scoped agent for a password')
        command('respond-wifi',password='fixture-password')
        wait(lambda:state()['wifi_connecting'] is None,'saved Wi-Fi activation finishes')
        check(state()['network']['wireless']=='Home' and state()['wifi_error'] is None,
              'in-panel network secret reaches NetworkManager')
        command('forget-wifi',uuid=home['uuid'])
        check(not any(profile['uuid']==home['uuid'] for profile in state()['network']['connections']),
              'saved Wi-Fi profile is deleted')
        command('set-airplane-mode',enabled=True)
        check(state()['airplane_mode'] and not state()['network']['wifi'] and not state()['bluetooth'],
              'airplane mode powers down wireless radios')
        command('set-airplane-mode',enabled=False)
        check(not state()['airplane_mode'] and state()['network']['wifi'] and state()['bluetooth'],
              'airplane mode restores previous radio states')
        command('set-brightness',percent=1)
        check(state()['brightness']==1,'brightness supports 1 percent')
        command('set-brightness',percent=55)
        command('set-bluetooth',enabled=True)
        headphones=next(device for device in state()['bluetooth_devices'] if device['paired'])
        check(headphones['battery']==78,'BlueZ Battery1 is reported')
        command('bluetooth-device',path=headphones['path'],operation='connect')
        check(any(device['connected'] for device in state()['bluetooth_devices']),'BlueZ connects paired devices')
        command('bluetooth-device',path=headphones['path'],operation='disconnect')
        check(not any(device['connected'] for device in state()['bluetooth_devices']),'BlueZ disconnects paired devices')
        speaker=next(device for device in state()['bluetooth_devices'] if not device['paired'])
        command('bluetooth-device',path=speaker['path'],operation='pair')
        wait(lambda:state()['bluetooth_prompt'],'BlueZ asks Knave to confirm pairing')
        check(state()['bluetooth_prompt']['kind']=={'confirm':'419627'},'BlueZ passkey is shown in the panel')
        command('respond-bluetooth',accepted=True,value='')
        wait(lambda:any(device['path']==speaker['path'] and device['paired'] for device in state()['bluetooth_devices']),
             'pairing confirmation reaches BlueZ')
        check(True,'accepting the displayed passkey pairs the device')
        command('bluetooth-device',path=speaker['path'],operation='remove')
        check(not any(device['path']==speaker['path'] for device in state()['bluetooth_devices']),
              'BlueZ removes the paired device')
        player=next(player for player in state()['media'] if player['name']=='Studio')
        check(player['title']=='Night Drive' and player['artist']=='Studio Quartet','MPRIS metadata loads')
        command('control-media',bus_name=player['bus_name'],operation='play-pause')
        check(not state()['media'][0]['playing'],'MPRIS pauses the selected player')
        command('control-media',bus_name=player['bus_name'],operation='next')
        check(state()['media'][0]['title']=='Second Track','MPRIS advances the track')
        command('set-power-profile',profile='power-saver')
        check(state()['brightness']==55 and state()['bluetooth'] and state()['power']['active']=='power-saver','brightness, Bluetooth and power profiles')
        for action,values in [('set-brightness',dict(percent=0)),('set-volume',dict(input=False,percent=101)),('set-charge-limit',dict(percent=49)),('set-night-light',dict(enabled=True,temperature=0,start=None,end=None)),('connect',dict(uuid='not-a-connection'))]:
            rejected=False
            try:command(action,**values)
            except GLib.Error:rejected=True
            check(rejected,'reject invalid '+action)
        command('set-night-light',enabled=True,temperature=3500,start=None,end=None)
        check(state()['night']['active'],'native Night Light enabled')
        time.sleep(.5)
        call('screenshot','night-light-warm')
        def blue(path):
            return float(subprocess.check_output(['magick',str(path),'-crop','300x30+880+50','-format','%[fx:mean.b]','info:'],text=True))
        check(blue(directory/'night-light-warm.png')<blue(directory/'quick-settings-main.png')*.8,'Night Light reduces rendered blue channel across the output')
        command('set-night-light',enabled=False,temperature=4000,start=None,end=None)
        check(not state()['night']['active'],'Night Light disabled')
        config=tomllib.loads((directory/'config.toml').read_text())
        check(config['quick_settings']['night_light']['temperature']==4000,'Night Light writes the isolated canonical configuration')
        call('key','Escape')
        wait(lambda:not state()['open'],'Escape closes quick settings')
        call('key','Super_L')
        wait(lambda:call('snapshot')['payload']['overview_visible'],'Overview opens')
        time.sleep(.8)
        call('screenshot','overview-before-settings')
        call('click',1248,18,1)
        wait(lambda:state()['open'] and not call('snapshot')['payload']['overview_visible'],'Overview hides before quick settings opens')
        check(True,'Overview quick-settings handoff')
        command('open-audio')
        wait(lambda:(fixture/'pavucontrol.launched').exists(),'pavucontrol launch')
        check(not state()['open'],'pavucontrol handoff closes panel')
        command('toggle')
        command('open-network')
        wait(lambda:(fixture/'nm-connection-editor.launched').exists(),'network editor launch')
        check(True,'additional network profiles launch nm-connection-editor')
        command('toggle')
        time.sleep(1)
        resources['normal']=samples()
        for _ in range(8):command('refresh')
        resources['stress']=samples()
        command('close')
        for pid,old in resources['idle_before'].items():
            new=resources['idle_after'].get(pid)
            if new:check(new['ticks']-old['ticks']<=5,'hidden process '+pid+' stays idle')
        for pid,old in resources['normal'].items():
            new=resources['stress'].get(pid)
            if new:check(new['threads']<=old['threads']+1 and new['fds']<=old['fds']+3,'bounded resources for '+pid)
        video=call('record-stop')
        report=dict(passed=True,checks=checks,resources=resources,video=video,hardware='D-Bus service fixtures and command adapters are isolated.')
        (directory/'quick-settings-result.json').write_text(json.dumps(report,indent=2)+'\n')
        print(json.dumps(report,indent=2))
    finally:
        try:
            if started:
                call('stop')
        finally:
            for process in (media,services,daemon):
                if process is not None:
                    process.terminate()
                    process.wait(timeout=5)

if __name__=='__main__':main()
